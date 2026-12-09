//! Each editable group retains the generation it was based on. Snapshots update
//! clean groups; completing one command never discards another group's draft.
use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Form {
    Node,
    Protocol,
    Family,
    Limit,
    Routing,
}
impl Form {
    const ALL: [Self; 5] = [
        Self::Node,
        Self::Protocol,
        Self::Family,
        Self::Limit,
        Self::Routing,
    ];

    pub(super) fn edited(id: usize) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|form| form.controls().contains(&id))
    }
    fn controls(self) -> &'static [usize] {
        match self {
            Self::Node => &[GROUPS, NODES, NODE_STRATEGY],
            Self::Protocol => &[PROTOCOL, STRATEGY],
            Self::Family => &[FAMILY],
            Self::Limit => &[LIMIT],
            Self::Routing => &[PROFILES],
        }
    }
    fn submitted(action: usize) -> &'static [Self] {
        match action {
            NODE => &[Self::Node],
            SELECT => &[Self::Protocol],
            APPLY_FAMILY => &[Self::Family],
            APPLY_LIMIT => &[Self::Limit],
            PROFILE => &[Self::Routing],
            APPLY => &Self::ALL,
            _ => &[],
        }
    }
}

#[derive(Default)]
pub(super) struct Forms {
    instance: Option<String>,
    generations: [Option<u64>; 5],
    pending: &'static [Form],
    pending_change: bool,
    rendering: bool,
}
impl Forms {
    pub(super) fn discard_page(&mut self, page: Page) {
        let forms: &[Form] = match page {
            Page::Proxies => &[Form::Node, Form::Protocol],
            Page::Tools => &[Form::Family, Form::Limit],
            Page::Profiles => &[Form::Routing],
            _ => &[],
        };
        for form in forms {
            self.generations[*form as usize] = None;
        }
    }
    pub(super) fn edit(&mut self, form: Form, generation: u64) {
        if !self.rendering {
            self.generations[form as usize].get_or_insert(generation);
        }
    }
    pub(super) fn generation(&self, action: usize, current: u64) -> u64 {
        match Form::submitted(action) {
            [form] => self.generations[*form as usize].unwrap_or(current),
            _ => current,
        }
    }
    pub(super) fn begin(&mut self, action: usize) {
        self.pending = Form::submitted(action);
        self.pending_change = matches!(
            action,
            NODE | SELECT
                | APPLY_FAMILY
                | APPLY_LIMIT
                | PROFILE
                | APPLY
                | MODE_RULE
                | MODE_GLOBAL
                | MODE_DIRECT
                | ADAPTIVE
                | SYSTEM_PROXY
                | CONNECT
        );
    }
    pub(super) fn complete(&mut self, confirmed: bool) -> bool {
        if confirmed {
            for form in self.pending {
                self.generations[*form as usize] = None;
            }
        }
        self.pending = &[];
        std::mem::take(&mut self.pending_change) && confirmed
    }
    pub(super) fn confirm_change(&mut self, previous: u64, confirmed: u64) {
        // Only our own confirmed, single-revision change can advance other
        // drafts. A poll, probe or external change cannot silently rebase them.
        if previous.checked_add(1) == Some(confirmed) {
            for generation in &mut self.generations {
                if *generation == Some(previous) {
                    *generation = Some(confirmed);
                }
            }
        }
    }
    pub(super) fn observe_instance(&mut self, instance: &str) {
        if self.instance.as_deref() != Some(instance) {
            self.generations = [None; 5];
            self.instance = Some(instance.into());
        }
    }
    fn clean(&self, form: Form) -> bool {
        self.generations[form as usize].is_none()
    }
}

impl App {
    pub(super) unsafe fn enable_forms(&self) {
        for form in Form::ALL {
            for id in form.controls() {
                unsafe {
                    EnableWindow(
                        self.h(*id),
                        (self.snapshot.is_some() && !self.forms.pending.contains(&form)) as i32,
                    );
                }
            }
        }
        unsafe {
            if selection(self.h(GROUPS)) > 0 {
                EnableWindow(self.h(NODE_STRATEGY), 0);
                let manual = self
                    .snapshot
                    .as_ref()
                    .and_then(|s| s.proxy_groups.get(selection(self.h(GROUPS)) - 1))
                    .is_some_and(|g| g.strategy == "manual");
                EnableWindow(self.h(NODE), (manual && !self.pending) as i32);
            }
        }
    }

    pub(super) unsafe fn show_node_form(&mut self, s: &Snapshot) {
        unsafe {
            let group = selection(self.h(GROUPS))
                .checked_sub(1)
                .and_then(|i| s.proxy_groups.get(i));
            SendMessageW(self.h(NODES), CB_RESETCONTENT, 0, 0);
            let members: Vec<_> = group.map_or_else(
                || s.nodes.iter().collect(),
                |g| {
                    g.member_indices
                        .iter()
                        .filter_map(|i| s.nodes.get(*i as usize))
                        .collect()
                },
            );
            for name in &members {
                SendMessageW(self.h(NODES), CB_ADDSTRING, 0, wide(name).as_ptr() as isize);
            }
            let selected = group
                .and_then(|g| g.selected_index)
                .and_then(|i| s.nodes.get(i as usize))
                .and_then(|name| members.iter().position(|n| *n == name))
                .unwrap_or(0);
            SendMessageW(self.h(NODES), CB_SETCURSEL, selected, 0);
            self.show_strategy(
                NODE_STRATEGY,
                group.map_or(s.node_strategy.as_str(), |g| g.strategy.as_str()),
            );
            self.show_node_status(s);
        }
    }
    pub(super) unsafe fn show_node_status(&mut self, s: &Snapshot) {
        unsafe {
            let group = selection(self.h(GROUPS))
                .checked_sub(1)
                .and_then(|i| s.proxy_groups.get(i));
            let strategy = group.map_or(s.node_strategy.as_str(), |g| g.strategy.as_str());
            let selected = group
                .and_then(|g| g.selected_index)
                .and_then(|i| s.nodes.get(i as usize));
            self.set(
                NODE_CURRENT,
                &format!(
                    "{} · 已确认 {} · {} 个成员",
                    strategy.parse::<Strategy>().map_or("未知", Strategy::label),
                    selected.map_or_else(
                        || if group.is_some() {
                            "按组策略"
                        } else {
                            s.nodes.first().map_or("—", String::as_str)
                        },
                        String::as_str
                    ),
                    group.map_or(s.nodes.len(), |g| g.member_indices.len())
                ),
            );
        }
    }
    pub(super) unsafe fn show_form(&mut self, s: &Snapshot) {
        // Native edits send EN_CHANGE even for programmatic text updates.
        self.forms.rendering = true;
        unsafe {
            if self.forms.clean(Form::Limit) {
                self.set(
                    LIMIT,
                    &format!("{:.6}", s.upload_bytes_per_second as f64 / 125_000.0),
                );
            }
            if self.forms.clean(Form::Family) {
                SendMessageW(
                    self.h(FAMILY),
                    CB_SETCURSEL,
                    match s.node_family.as_str() {
                        "ipv4-only" => 1,
                        "ipv6-only" => 2,
                        _ => 0,
                    },
                    0,
                );
            }
            if self.forms.clean(Form::Node) {
                let current = (selection(self.h(GROUPS)) > 0).then(|| text(self.h(GROUPS)));
                SendMessageW(self.h(GROUPS), CB_RESETCONTENT, 0, 0);
                SendMessageW(
                    self.h(GROUPS),
                    CB_ADDSTRING,
                    0,
                    wide("默认节点策略").as_ptr() as isize,
                );
                for group in &s.proxy_groups {
                    SendMessageW(
                        self.h(GROUPS),
                        CB_ADDSTRING,
                        0,
                        wide(&group.name).as_ptr() as isize,
                    );
                }
                let index = current
                    .and_then(|name| s.proxy_groups.iter().position(|g| g.name == name))
                    .map_or(0, |i| i + 1);
                SendMessageW(self.h(GROUPS), CB_SETCURSEL, index, 0);
                self.show_node_form(s);
            }
            if self.forms.clean(Form::Protocol) {
                self.show_strategy(STRATEGY, &s.protocol_strategy);
                let protocol = s
                    .protocol_order
                    .first()
                    .map(|p| p.to_ascii_lowercase())
                    .unwrap_or_default();
                SendMessageW(
                    self.h(PROTOCOL),
                    CB_SETCURSEL,
                    match protocol.as_str() {
                        "quota" => 1,
                        "folio" => 2,
                        _ => 0,
                    },
                    0,
                );
            }
            if self.forms.clean(Form::Routing) {
                SendMessageW(
                    self.h(PROFILES),
                    CB_SETCURSEL,
                    match s.routing_profile.as_str() {
                        "proxy-all" => 1,
                        "bypass-cn" => 2,
                        _ => 0,
                    },
                    0,
                );
            }
        }
        self.forms.rendering = false;
    }

    unsafe fn show_strategy(&self, id: usize, value: &str) {
        let index = value
            .parse::<Strategy>()
            .ok()
            .and_then(|value| Strategy::ALL.iter().position(|s| *s == value))
            .unwrap_or(usize::MAX);
        unsafe { SendMessageW(self.h(id), CB_SETCURSEL, index, 0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn failed_save_preserves_draft_and_other_groups_only_rebase_after_confirmation() {
        let mut forms = Forms::default();
        forms.observe_instance("instance-a");
        forms.edit(Form::Limit, 4);
        forms.edit(Form::Node, 4);
        forms.begin(APPLY_LIMIT);
        assert!(!forms.complete(false));
        assert_eq!(forms.generation(APPLY_LIMIT, 5), 4);
        forms.observe_instance("instance-a");
        assert_eq!(forms.generation(APPLY_LIMIT, 5), 4);
        assert!(!forms.clean(Form::Limit));
        assert!(forms.pending.is_empty());
        forms.begin(APPLY_LIMIT);
        assert!(forms.complete(true));
        forms.confirm_change(4, 5);
        assert!(forms.clean(Form::Limit));
        assert_eq!(forms.generation(NODE, 6), 5);
        forms.confirm_change(5, 7);
        assert_eq!(forms.generation(NODE, 7), 5);
        forms.discard_page(Page::Tools);
        assert_eq!(forms.generation(APPLY_LIMIT, 7), 7);
        assert_eq!(forms.generation(NODE, 7), 5);
        forms.observe_instance("instance-b");
        assert!(forms.clean(Form::Node));
    }
}
