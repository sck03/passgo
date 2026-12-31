//! Offline rule transactions. No network lookup and no live-runtime ownership.
use super::{ClientConfig, editor, store::Store};
use crate::{Error, Result};
use passgo_control::profile::{
    Action, Response,
    rules::{self, Kind, Page, Summary},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::Path;

fn invalid() -> Error {
    Error::Config("RULE_EDIT_INVALID")
}
fn documents(config: &ClientConfig, kind: Kind) -> Result<Vec<Value>> {
    let value = match kind {
        Kind::Route => serde_json::to_value(&config.rules),
        Kind::Dns => serde_json::to_value(
            &config
                .dns
                .as_ref()
                .ok_or(Error::Config("DNS_DISABLED"))?
                .rules,
        ),
    }
    .map_err(|_| invalid())?;
    Ok(value.as_array().ok_or_else(invalid)?.clone())
}
fn page(config: &ClientConfig, revision: String, kind: Kind, offset: usize) -> Result<Response> {
    let (total, items) = match kind {
        Kind::Route => (
            config.rules.len(),
            config
                .rules
                .iter()
                .enumerate()
                .skip(offset)
                .take(32)
                .map(|(index, r)| Summary {
                    index,
                    name: r.name.clone(),
                })
                .collect(),
        ),
        Kind::Dns => {
            use crate::dns::rules::ResolverPath;
            let rules = &config
                .dns
                .as_ref()
                .ok_or(Error::Config("DNS_DISABLED"))?
                .rules;
            (
                rules.len(),
                rules
                    .iter()
                    .enumerate()
                    .skip(offset)
                    .take(32)
                    .map(|(index, r)| Summary {
                        index,
                        name: format!(
                            "DNS {} · {}",
                            index + 1,
                            match r.resolver {
                                ResolverPath::Route => "route",
                                ResolverPath::Direct => "direct",
                                ResolverPath::Proxy => "proxy",
                                ResolverPath::Reject => "reject",
                            }
                        ),
                    })
                    .collect(),
            )
        }
    };
    if offset > total {
        return Err(invalid());
    }
    Ok(Response {
        rules: Some(Page {
            revision,
            offset,
            total,
            items,
        }),
        ..Response::empty()
    })
}
fn commit(
    path: &Path,
    owner: Option<&Store>,
    revision: &str,
    output: Option<String>,
    kind: Kind,
    mutate: impl FnOnce(&mut Vec<Value>) -> Result<()>,
) -> Result<Response> {
    let (store, mut config, current) = if output.is_some() {
        let (c, r) = editor::load(path)?;
        (None, c, r)
    } else {
        let (s, c) = Store::open_for(path, owner)?;
        let r = s.revision();
        (Some(s), c, r)
    };
    if current != revision {
        return Err(Error::Config("PROFILE_CONFLICT"));
    }
    let mut docs = documents(&config, kind)?;
    mutate(&mut docs)?;
    match kind {
        Kind::Route => {
            config.rules = serde_json::from_value(Value::Array(docs)).map_err(|_| invalid())?
        }
        Kind::Dns => {
            config.dns.as_mut().ok_or_else(invalid)?.rules =
                serde_json::from_value(Value::Array(docs)).map_err(|_| invalid())?
        }
    }
    let path = path.canonicalize()?;
    config.resolve(path.parent().ok_or_else(invalid)?)?;
    let text = match &store {
        Some(store) => store.render(&config),
        None => super::document::encode_for_path(
            output.as_deref().map(Path::new).ok_or_else(invalid)?,
            &config,
        ),
    }
    .map_err(|_| invalid())?;
    if text.len() > super::MAX_CONFIG {
        return Err(invalid());
    }
    let revision = hex::encode(Sha256::digest(text.as_bytes()));
    let response = page(&config, revision, kind, 0)?;
    if serde_json::to_vec(&response).map_err(|_| invalid())?.len()
        > passgo_control::profile::MAX_MESSAGE
    {
        return Err(invalid());
    }
    if let Some(output) = output {
        if editor::load(&path)?.1 != current {
            return Err(Error::Config("PROFILE_CONFLICT"));
        }
        editor::create_file(Path::new(&output), text.as_bytes())?;
    } else {
        store.ok_or_else(invalid)?.save_text(&text)?;
    }
    Ok(response)
}
pub(super) fn execute(path: &Path, action: Action, owner: Option<&Store>) -> Result<Response> {
    match action {
        Action::Draft {
            revision,
            index,
            kind,
            document,
            selection,
            edit,
        } => {
            let mut rule =
                rules::present(kind, document, selection, edit).map_err(Error::Config)?;
            rule.revision = revision;
            rule.index = index;
            Ok(Response {
                rule: Some(rule),
                ..Response::empty()
            })
        }
        Action::Rules { kind, offset } => {
            let (c, r) = editor::load_display(path)?;
            page(&c, r, kind, offset)
        }
        Action::Rule { kind, index } => {
            let (c, r) = editor::load_display(path)?;
            let document = if let Some(index) = index {
                documents(&c, kind)?
                    .get(index)
                    .cloned()
                    .ok_or_else(invalid)?
            } else if kind == Kind::Route {
                json!({"name":"新规则","action":"proxy","match":{"domain_suffix":["example.invalid"]}})
            } else {
                json!({"resolver":"route","match":{"domain_suffix":["example.invalid"]}})
            };
            let mut rule = rules::present(kind, document, vec![], None).map_err(Error::Config)?;
            rule.revision = r;
            rule.index = index;
            Ok(Response {
                rule: Some(rule),
                ..Response::empty()
            })
        }
        Action::PutRule {
            revision,
            kind,
            index,
            document,
            output,
        } => commit(path, owner, &revision, output, kind, |docs| {
            if let Some(index) = index {
                *docs.get_mut(index).ok_or_else(invalid)? = document;
            } else {
                docs.push(document);
            }
            Ok(())
        }),
        Action::RemoveRule {
            revision,
            kind,
            index,
            output,
        } => commit(path, owner, &revision, output, kind, |docs| {
            if index >= docs.len() {
                return Err(invalid());
            }
            docs.remove(index);
            Ok(())
        }),
        Action::MoveRule {
            revision,
            kind,
            from,
            to,
            output,
        } => commit(path, owner, &revision, output, kind, |docs| {
            if from >= docs.len() || to >= docs.len() {
                return Err(invalid());
            }
            let rule = docs.remove(from);
            docs.insert(to, rule);
            Ok(())
        }),
        Action::Explain {
            host,
            port,
            network,
            query_type,
        } => Ok(Response {
            explanation: Some(super::explain::evaluate(
                path, host, port, &network, query_type,
            )?),
            ..Response::empty()
        }),
        _ => Err(invalid()),
    }
}
