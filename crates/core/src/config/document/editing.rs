//! Keep the user's formatting on simple edits. Only accept a patch after a
//! full reload, including relative paths, rule compilation and validation.
use super::{ClientConfig, Result, decode, encode_for_path, verify};
use std::path::Path;

pub(in crate::config) fn render(path: &Path, bytes: &[u8], next: &ClientConfig) -> Result<String> {
    let root = path.parent().unwrap_or_else(|| Path::new("."));
    if let Some(text) = patch(bytes, next)
        && let Ok(restored) = ClientConfig::parse(text.as_bytes(), root)
        && verify(&restored, next).is_ok()
    {
        return Ok(text);
    }
    let text = encode_for_path(path, next)?;
    verify(&ClientConfig::parse(text.as_bytes(), root)?, next)?;
    Ok(text)
}

fn patch(bytes: &[u8], next: &ClientConfig) -> Option<String> {
    let source = std::str::from_utf8(bytes).ok()?;
    let old = serde_json::to_value(decode(bytes).ok()?).ok()?;
    let new = serde_json::to_value(next).ok()?;
    // These fields use only numbers, flags, known enum names and lists of
    // enum names. Their JSON literals work both in YAML and in TOML.
    let mut edits = changes(
        &old,
        &new,
        &[
            "adaptive_upload",
            "upload_bytes_per_second",
            "protocols",
            "carriers",
            "protocol_strategy",
            "node_strategy",
            "family",
            "default_udp_mode",
        ],
    );
    let mut routing = changes(&old["routing"], &new["routing"], &["mode", "profile"]);
    if edits.is_empty() && routing.is_empty() {
        // Runtime paths may be absolute even if the document is unchanged.
        // The caller re-resolves and compares every field before accepting it.
        return Some(source.to_owned());
    }
    let (bom, source) = source
        .strip_prefix('\u{feff}')
        .map_or(("", source), |s| ("\u{feff}", s));
    let toml = super::is_toml(source);
    let sep = if toml { '=' } else { ':' };
    let newline = if source.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut result = String::from(bom);
    let mut lines = source.split_inclusive('\n').peekable();
    while let Some(line) = lines.next_if(|s| code(s).is_empty() || !toml && code(s) == "---") {
        result.push_str(line);
    }
    let insert = result.len();
    let mut table = false;
    let mut section = None;
    let mut indent = "";
    let mut in_routing = false;
    while let Some(line) = lines.next() {
        let entry = code(line);
        let root = !line.starts_with(char::is_whitespace);
        if toml && entry.starts_with('[') {
            table = true;
            in_routing = entry == "[routing]";
        } else if !toml && root && !entry.is_empty() {
            in_routing = entry == "routing:";
        }
        if in_routing && section.is_none() {
            if !toml {
                let child = lines.clone().find(|s| !code(s).is_empty())?;
                indent = &child[..child.len() - child.trim_start().len()];
                if indent.is_empty() {
                    return None;
                }
            }
            result.push_str(line);
            section = Some(result.len());
            continue;
        }
        let fields = if in_routing
            && (toml
                || line
                    .strip_prefix(indent)
                    .is_some_and(|s| !s.starts_with(char::is_whitespace)))
        {
            &mut routing
        } else if !table && root {
            &mut edits
        } else {
            result.push_str(line);
            continue;
        };
        if let Some((key, rest)) = line.split_once(sep)
            && let Some(value) = fields.remove(key.trim().replace('-', "_").as_str())
        {
            let body = code(rest);
            if value.is_array() && (body.is_empty() || body == "[") {
                result.push_str(line);
                write_list(&mut result, &mut lines, value, body == "[", newline)?;
                continue;
            }
            let suffix = rest.split('#').next()?.trim_end().len();
            result.push_str(key);
            result.push(sep);
            result.push(' ');
            result.push_str(&value.to_string());
            result.push_str(&rest[suffix..]);
        } else {
            result.push_str(line);
        }
    }
    let format_fields = |fields: Edits<'_>, pad: &str| -> String {
        fields
            .into_iter()
            .map(|(key, value)| {
                let key = key.replace('_', "-");
                let op = if toml { " = " } else { ": " };
                format!("{pad}{key}{op}{value}{newline}")
            })
            .collect()
    };
    if !routing.is_empty() {
        if let Some(pos) = section {
            result.insert_str(pos, &format_fields(routing, indent));
        } else if toml {
            result.push_str(&format!("{newline}[routing]{newline}"));
            result.push_str(&format_fields(routing, ""));
        } else {
            result.insert_str(
                insert,
                &format!("routing:{newline}{}", format_fields(routing, "  ")),
            );
        }
    }
    result.insert_str(insert, &format_fields(edits, ""));
    Some(result)
}

type Edits<'a> = std::collections::BTreeMap<&'static str, &'a serde_json::Value>;

fn changes<'a>(
    old: &serde_json::Value,
    new: &'a serde_json::Value,
    keys: &[&'static str],
) -> Edits<'a> {
    keys.iter()
        .copied()
        .filter(|&key| old[key] != new[key] && !new[key].is_null())
        .map(|key| (key, &new[key]))
        .collect()
}

// Only applied to the enum, integer and flag fields above. Quoted paths,
// rules and other arbitrary strings are deliberately left to the decoder.
fn code(line: &str) -> &str {
    line.split_once('#').map_or(line, |(body, _)| body).trim()
}

fn write_list(
    out: &mut String,
    lines: &mut std::iter::Peekable<std::str::SplitInclusive<'_, char>>,
    value: &serde_json::Value,
    brackets: bool,
    newline: &str,
) -> Option<()> {
    let mut entries = std::collections::BTreeMap::new();
    let mut pad = None;
    while let Some(row) = lines.next_if(|line| {
        let s = code(line);
        s.is_empty()
            || if brackets {
                !s.starts_with(']')
            } else {
                s.starts_with("- ")
            }
    }) {
        let s = code(row);
        if s.is_empty() {
            out.push_str(row);
            continue;
        }
        let key = if brackets {
            s.trim_end_matches(',')
        } else {
            s.strip_prefix("- ")?
        };
        let key = key.trim().trim_matches(['\'', '"']);
        if !key.bytes().all(|v| v.is_ascii_alphanumeric() || v == b'-') {
            return None;
        }
        pad.get_or_insert(&row[..row.len() - row.trim_start().len()]);
        entries.insert(key, row);
    }
    let pad = pad?;
    for item in value.as_array()? {
        if let Some(row) = entries.remove(item.as_str()?) {
            let body = row.split('#').next()?.trim_end();
            out.push_str(body);
            if brackets && !body.ends_with(',') {
                out.push(',');
            }
            out.push_str(&row[body.len()..]);
            if !row.ends_with('\n') {
                out.push_str(newline);
            }
        } else if brackets {
            out.push_str(&format!("{pad}{item},{newline}"));
        } else {
            out.push_str(&format!("{pad}- {item}{newline}"));
        }
    }
    entries.is_empty().then_some(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn list_and_nested_edits_keep_annotations_and_unrelated_relative_paths() {
        for (file, body) in [
            (
                "profile.yaml",
                r#"---
listen: ["[::1]:7890"]
protocols: # order
  - anchor # stays with anchor
  - quota # stays with quota
routing: # route
    profile: balanced # active
proxies:
  - name: A
    host: "::1"
    port: 443
    server-name: proxy.example.org
    ca-file: "certs/test #1.pem"
"#,
            ),
            (
                "profile.toml",
                r#"listen = ["[::1]:7890"]
protocols = [ # order
    "anchor", # stays with anchor
    "quota" # stays with quota
]
[routing] # route
profile = "balanced" # active
[[proxies]]
name = "A"
host = "::1"
port = 443
server-name = "proxy.example.org"
ca-file = "certs/test #1.pem"
"#,
            ),
        ] {
            let path = std::env::temp_dir().join(file);
            let source = format!("\u{feff}# keep\n{body}").replace('\n', "\r\n");
            let mut next = ClientConfig::parse(source.as_bytes(), path.parent().unwrap()).unwrap();
            next.protocols.reverse();
            next.routing.mode = crate::route::OutboundMode::Global;
            next.routing.profile = crate::route::Profile::ProxyAll;
            let edited = render(&path, source.as_bytes(), &next).unwrap();
            assert!(edited.starts_with("\u{feff}# keep\r\n"), "{edited}");
            assert!(!edited.replace("\r\n", "").contains('\n'));
            for comment in [
                "# order",
                "# stays with anchor",
                "# stays with quota",
                "# route",
                "# active",
                "certs/test #1.pem",
            ] {
                assert_eq!(edited.matches(comment).count(), 1, "{edited}");
            }
            assert!(edited.find("# stays with quota") < edited.find("# stays with anchor"));
            next.protocols.insert(0, passgo_protocol::Protocol::Folio);
            let extended = render(&path, edited.as_bytes(), &next).unwrap();
            assert!(extended.contains("# order"));
            assert_eq!(render(&path, extended.as_bytes(), &next).unwrap(), extended);
        }
    }
}
