//! Render only changed, filtered rows. The list's selection belongs to a flow ID.
use super::*;
use std::ops::Range;

fn fields(f: &FlowView) -> [&str; 6] {
    [
        &f.node,
        &f.protocol,
        &f.carrier,
        &f.mode,
        &f.node_family,
        &f.target_family,
    ]
}
fn matches(f: &FlowView, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    let path = if f.selection_reason == "DIRECT_RULE" {
        "直连 direct"
    } else {
        "代理 proxy"
    };
    path.contains(query)
        || f.id.to_string().contains(query)
        || fields(f)
            .iter()
            .any(|field| field.to_lowercase().contains(query))
}
/// Changed indices in the new table. Removing a tail only changes the item count.
fn update_rows<'a>(
    rows: &mut Vec<FlowView>,
    flows: impl Iterator<Item = &'a FlowView>,
) -> Range<usize> {
    let mut first = None;
    let mut end = 0;
    let mut len = 0;
    for f in flows {
        let i = len;
        len += 1;
        match rows.get_mut(i) {
            Some(old) if old.id == f.id && fields(old) == fields(f) => continue,
            Some(old) => old.clone_from(f),
            None => rows.push(f.clone()),
        }
        first.get_or_insert(i);
        end = len;
    }
    rows.truncate(len);
    first.unwrap_or(0)..end
}

impl App {
    pub(super) unsafe fn filter(&mut self, reset_selection: bool) {
        unsafe {
            let query = text(self.h(FILTER)).to_lowercase();
            let list = self.h(FLOWS);
            let selected = SendMessageW(list, LVM_GETNEXTITEM, usize::MAX, LVNI_SELECTED as isize);
            let selected_id = self.rows.get(selected as usize).map(|f| f.id);
            let old_count = self.rows.len();
            let flows = self
                .snapshot
                .iter()
                .flat_map(|s| &s.flows)
                .filter(|f| matches(f, &query));
            let dirty = update_rows(&mut self.rows, flows);
            let count = self.rows.len();
            if count != old_count {
                SendMessageW(
                    list,
                    LVM_SETITEMCOUNT,
                    count,
                    (LVSICF_NOSCROLL | LVSICF_NOINVALIDATEALL) as isize,
                );
            }
            if !dirty.is_empty() {
                SendMessageW(list, LVM_REDRAWITEMS, dirty.start, (dirty.end - 1) as isize);
            }
            if let Some(id) = selected_id
                && (reset_selection || self.rows.get(selected as usize).map(|f| f.id) != Some(id))
            {
                let mut state = LVITEMW {
                    stateMask: LVIS_SELECTED | LVIS_FOCUSED,
                    ..std::mem::zeroed()
                };
                SendMessageW(
                    list,
                    LVM_SETITEMSTATE,
                    usize::MAX,
                    &state as *const _ as isize,
                );
                if !reset_selection && let Some(i) = self.rows.iter().position(|f| f.id == id) {
                    state.state = state.stateMask;
                    SendMessageW(list, LVM_SETITEMSTATE, i, &state as *const _ as isize);
                }
            }
            self.set(COUNT, &format!("{count} 条"));
            self.set(
                EMPTY,
                if self.snapshot.is_none() {
                    "等待后台核心连接\r\n连接建立后显示实时业务记录"
                } else if query.is_empty() {
                    "暂无活动连接\r\n业务建立后显示实际协议、承载与地址族"
                } else {
                    "没有匹配的连接\r\n尝试其他节点、协议或承载名称"
                },
            );
            let empty = self.h(EMPTY);
            let show = self.page == Page::Connections && count == 0;
            if (GetWindowLongPtrW(empty, GWL_STYLE) as u32 & WS_VISIBLE != 0) != show {
                if show {
                    SetWindowPos(
                        empty,
                        HWND_TOP,
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                    );
                } else {
                    ShowWindow(empty, SW_HIDE);
                }
            }
        }
    }
    pub(super) unsafe fn cell(&self, info: *mut NMLVDISPINFOW) {
        unsafe {
            let item = &mut (*info).item;
            if item.mask & LVIF_TEXT == 0 || item.pszText.is_null() || item.cchTextMax <= 0 {
                return;
            }
            let value = self
                .rows
                .get(item.iItem as usize)
                .map(|f| match item.iSubItem {
                    0 => f.id.to_string(),
                    1 => f.node.clone(),
                    2 => f.protocol.clone(),
                    3 => f.carrier.clone(),
                    4 => f.mode.clone(),
                    5 => f.node_family.clone(),
                    6 => f.target_family.clone(),
                    _ => String::new(),
                })
                .unwrap_or_default();
            let value = wide(&value);
            let n = (value.len() - 1).min(item.cchTextMax as usize - 1);
            std::ptr::copy_nonoverlapping(value.as_ptr(), item.pszText, n);
            *item.pszText.add(n) = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_visible_fields_dirty_rows_even_when_count_is_unchanged() {
        let mut f = FlowView {
            id: 4,
            ..Default::default()
        };
        let mut rows = Vec::new();
        assert_eq!(update_rows(&mut rows, [&f].into_iter()), 0..1);
        f.application_download_bytes = 999;
        assert!(update_rows(&mut rows, [&f].into_iter()).is_empty());
        f.target_family = "IPv6".into();
        assert!(matches(&f, "ipv6"));
        assert!(matches(&f, "代理"));
        f.selection_reason = "DIRECT_RULE".into();
        assert!(matches(&f, "direct"));
        assert!(!matches(&f, "代理"));
        assert_eq!(update_rows(&mut rows, [&f].into_iter()), 0..1);
        f.id = 9;
        assert_eq!(update_rows(&mut rows, [&f].into_iter()), 0..1);
        assert_eq!(rows[0].id, 9);
        assert!(update_rows(&mut rows, std::iter::empty()).is_empty());
        assert!(rows.is_empty());
    }
}
