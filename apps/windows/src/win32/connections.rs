//! Render only changed, filtered rows. The list's selection belongs to a flow ID.
use super::*;
use std::ops::Range;

#[derive(Default)]
pub(super) struct Sort {
    column: i32,
    descending: bool,
}
impl Sort {
    pub fn toggle(&mut self, column: i32) {
        self.descending = if self.column == column {
            !self.descending
        } else {
            column >= 7
        };
        self.column = column;
    }
    fn compare(&self, a: &FlowView, b: &FlowView) -> std::cmp::Ordering {
        let order = match self.column {
            1..=6 => {
                let i = self.column as usize - 1;
                fields(a)[i].cmp(fields(b)[i])
            }
            7 => a.application_upload_bytes.cmp(&b.application_upload_bytes),
            8 => a
                .application_download_bytes
                .cmp(&b.application_download_bytes),
            _ => a.id.cmp(&b.id),
        };
        (if self.descending {
            order.reverse()
        } else {
            order
        })
        .then_with(|| a.id.cmp(&b.id))
    }
}

pub(super) fn describe(f: &FlowView) -> String {
    let mut report = format!(
        "连接 #{} · {}\n{} / {} · {}\n到节点 {} · 到目标 {}\n应用上传 {} B · 下载 {} B\n配置版本 {} · 网络版本 {}\n{}",
        f.id,
        f.node,
        f.protocol,
        f.carrier,
        f.mode,
        f.node_family,
        f.target_family,
        f.application_upload_bytes,
        f.application_download_bytes,
        f.configuration_generation,
        f.network_generation,
        passgo_control::selection_explanation(&f.selection_reason)
    );
    if let Some(n) = f.negotiated_payload {
        report.push_str(&format!("\n协商载荷 {n} B"));
    }
    if let Some(window) = f.negotiated_window {
        report.push_str(&format!("\n协商窗口上界 {window} B（按进展增长）"));
    }
    if let Some(port) = f.node_port {
        report.push_str(&format!("\n入口端口 {port}"));
    }
    if let Some(port) = f.download_port {
        report.push_str(&format!("\n下行端口 {port}"));
    }
    if !f.download_carrier.is_empty() {
        report.push_str(&format!("\n下行承载 {}", f.download_carrier));
    }
    if !f.download_family.is_empty() {
        report.push_str(&format!("\n下行到节点 {}", f.download_family));
    }
    if let Some(quality) = &f.download_quality {
        report.push_str(&format!(
            "\n下行 QUIC RTT {} ms · 累计丢失/发送 {}/{} · 载荷 MTU {} B",
            quality.rtt_ms, quality.lost_packets, quality.sent_packets, quality.datagram_mtu
        ));
    }
    if !f.profile.is_empty() {
        report.push_str(&format!("\n交付配置 {}", f.profile));
    }
    if let Some(d) = &f.datagrams {
        report.push_str(&format!(
            "\n提交 {} · 匹配 {} · 队列丢弃 {} · 应用丢弃 {} · 超限 {} · 发送失败 {}",
            d.sent, d.received, d.queue_dropped, d.application_dropped, d.too_large, d.send_failed
        ));
    }
    report
}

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
            Some(old) if old.id == f.id && fields(old) == fields(f) => {
                if old.application_upload_bytes == f.application_upload_bytes
                    && old.application_download_bytes == f.application_download_bytes
                {
                    continue;
                }
                old.application_upload_bytes = f.application_upload_bytes;
                old.application_download_bytes = f.application_download_bytes;
            }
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
    pub(super) unsafe fn selected_flow(&self) -> Option<&FlowView> {
        let index = unsafe {
            SendMessageW(
                self.h(FLOWS),
                LVM_GETNEXTITEM,
                usize::MAX,
                LVNI_SELECTED as isize,
            )
        };
        let id = self.rows.get(index as usize)?.id;
        self.snapshot.as_ref()?.flows.iter().find(|f| f.id == id)
    }
    pub(super) unsafe fn filter(&mut self, reset_selection: bool) {
        unsafe {
            let query = text(self.h(FILTER)).to_lowercase();
            let list = self.h(FLOWS);
            let selected = SendMessageW(list, LVM_GETNEXTITEM, usize::MAX, LVNI_SELECTED as isize);
            let selected_id = self.rows.get(selected as usize).map(|f| f.id);
            let old_count = self.rows.len();
            let mut flows: Vec<_> = self
                .snapshot
                .iter()
                .flat_map(|s| &s.flows)
                .filter(|f| matches(f, &query))
                .collect();
            flows.sort_unstable_by(|a, b| self.sort.compare(a, b));
            let dirty = update_rows(&mut self.rows, flows.into_iter());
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
            self.set(
                COUNT,
                &if self.snapshot.is_some() {
                    format!(
                        "{count}/{} 条",
                        self.snapshot.as_ref().map_or(0, |s| s.flows_total)
                    )
                } else {
                    "未知".into()
                },
            );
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
                    7 => quantity(f.application_upload_bytes as f64),
                    8 => quantity(f.application_download_bytes as f64),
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
        assert_eq!(update_rows(&mut rows, [&f].into_iter()), 0..1);
        assert_eq!(rows[0].application_download_bytes, 999);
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
    #[test]
    fn traffic_order_is_numeric_and_stable() {
        let a = FlowView {
            id: 1,
            application_download_bytes: 9,
            ..Default::default()
        };
        let mut b = FlowView {
            id: 2,
            application_download_bytes: 100,
            ..Default::default()
        };
        let mut sort = Sort::default();
        sort.toggle(8);
        assert!(sort.compare(&a, &b).is_gt());
        sort.toggle(8);
        assert!(sort.compare(&a, &b).is_lt());
        b.application_download_bytes = 9;
        sort.toggle(8);
        assert!(sort.compare(&a, &b).is_lt());
    }
}
