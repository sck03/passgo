//! Immutable protocol descriptions. Registration never creates a runtime or a socket.
use crate::Protocol;
use serde::Serialize;

#[derive(Clone, Copy, Serialize)]
pub struct Descriptor {
    pub id: Protocol,
    pub key: &'static str,
    pub label: &'static str,
    pub http: &'static str,
    pub prefix: &'static str,
    pub resume: bool,
    pub repair: bool,
    pub bounded_age: bool,
}
impl Descriptor {
    pub fn description(&self) -> &'static str {
        match self.id {
            Protocol::Anchor => "TCP 可在同一服务实例续接；UDP 不重放未知交付。原生数据报要求 H3。",
            Protocol::Quota => "按业务类别与信用转发；支持本地排队期限。原生数据报要求 H3。",
            Protocol::Folio => "可靠转发或 H3 补页修复；拥塞时减少可选冗余。UDP 到期不重放。",
            Protocol::Weave => "同一目标分离上下行请求，可用不同承载；原生 UDP 使用主路径。",
            Protocol::Mosaic => "H3 支持原生分片和滑动编码；TCP 可可靠补洞，UDP 到期不重放。",
        }
    }
    pub fn profiles(&self) -> &'static [&'static str] {
        match self.id {
            Protocol::Folio => &["plain", "page-repair"],
            Protocol::Mosaic => &["plain", "sliding-code"],
            Protocol::Weave => &["split-download", "native-primary"],
            _ => &["plain"],
        }
    }
    pub fn directional(&self) -> bool {
        self.id == Protocol::Weave
    }
    pub fn session_handle(&self) -> bool {
        self.resume || self.directional()
    }
    pub fn fragmented_udp(&self) -> bool {
        self.id == Protocol::Mosaic
    }
    pub fn legacy_repair_flag(&self) -> bool {
        self.id == Protocol::Folio
    }
}
#[derive(Clone, Copy)]
pub enum ControlKind {
    Attach,
    Status,
    Download,
}
pub struct Control {
    pub session: [u8; 32],
    pub kind: ControlKind,
}

pub const DESCRIPTORS: [Descriptor; 5] = [
    Descriptor {
        id: Protocol::Anchor,
        key: "anchor",
        label: "Anchor · 锚桥",
        http: "passgo-anchor",
        prefix: "A",
        resume: true,
        repair: false,
        bounded_age: false,
    },
    Descriptor {
        id: Protocol::Quota,
        key: "quota",
        label: "Quota · 时契",
        http: "passgo-quota",
        prefix: "B",
        resume: false,
        repair: false,
        bounded_age: true,
    },
    Descriptor {
        id: Protocol::Folio,
        key: "folio",
        label: "Folio · 补页",
        http: "passgo-folio",
        prefix: "C",
        resume: false,
        repair: true,
        bounded_age: false,
    },
    Descriptor {
        id: Protocol::Weave,
        key: "weave",
        label: "Weave · 织流",
        http: "passgo-weave",
        prefix: "D",
        resume: false,
        repair: false,
        bounded_age: false,
    },
    Descriptor {
        id: Protocol::Mosaic,
        key: "mosaic",
        label: "Mosaic · 融片",
        http: "passgo-mosaic",
        prefix: "E",
        resume: false,
        repair: true,
        bounded_age: true,
    },
];

impl Protocol {
    pub fn control(self, frame: &crate::wire::Frame) -> crate::Result<Option<Control>> {
        let kind = match (self, frame.op.as_str()) {
            (Self::Anchor, "ATTACH") => ControlKind::Attach,
            (Self::Anchor, "STATUS") => ControlKind::Status,
            (Self::Weave, "BIND") => ControlKind::Download,
            _ => return Ok(None),
        };
        if frame.uint(0)? != 1 {
            return Err(crate::Error::Version);
        }
        let session = frame
            .data(1)?
            .as_ref()
            .try_into()
            .map_err(|_| crate::Error::Protocol)?;
        Ok(Some(Control { session, kind }))
    }
    pub fn bind_request(
        self,
        session: [u8; 32],
        attempt: [u8; 16],
    ) -> crate::Result<crate::wire::Frame> {
        if self == Self::Weave {
            Ok(crate::weave::bind(session, attempt))
        } else {
            Err(crate::Error::Capability)
        }
    }
    pub fn verify_binding(
        self,
        frame: &crate::wire::Frame,
        attempt: [u8; 16],
    ) -> crate::Result<()> {
        if self == Self::Weave {
            crate::weave::validate_bound(frame, attempt)
        } else {
            Err(crate::Error::Capability)
        }
    }
    pub fn descriptor(self) -> &'static Descriptor {
        &DESCRIPTORS[self as usize]
    }
    pub fn key(self) -> &'static str {
        self.descriptor().key
    }
    pub fn parse(key: &str) -> Option<Self> {
        DESCRIPTORS
            .iter()
            .find(|d| d.key.eq_ignore_ascii_case(key))
            .map(|d| d.id)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn registrations_have_distinct_wire_names_and_correct_enum_identity() {
        let mut names = std::collections::HashSet::new();
        let mut prefixes = std::collections::HashSet::new();
        for protocol in Protocol::ALL {
            let descriptor = protocol.descriptor();
            assert!(descriptor.id == protocol);
            assert!(names.insert(descriptor.http));
            assert!(prefixes.insert(descriptor.prefix));
            assert!(Protocol::parse(descriptor.key) == Some(protocol));
        }
    }
}
