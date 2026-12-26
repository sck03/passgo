//! Known operations borrow static names; malformed test/input names remain rejectable.
use std::{borrow::Cow, ops::Deref};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Operation(Cow<'static, str>);
#[derive(Clone, Copy)]
pub enum Category {
    Data,
    Control,
    Repair,
    Redundancy,
    Recovery,
}
impl Operation {
    pub fn category(&self) -> Category {
        match self.as_str() {
            "BYTES" | "PACKET" | "SYMBOL" | "SOURCE" => Category::Data,
            "FILL" | "FILL_BYTES" => Category::Repair,
            "PARITY" | "CODE" => Category::Redundancy,
            "ATTACH" | "ATTACHED" | "STATUS" | "STATE" => Category::Recovery,
            _ => Category::Control,
        }
    }
    pub fn as_str(&self) -> &str {
        self.0.as_ref()
    }
}
impl From<&str> for Operation {
    fn from(name: &str) -> Self {
        let known = [
            "OPEN",
            "OK",
            "OFFER",
            "ACCEPT",
            "ERROR",
            "REJECT",
            "BYTES",
            "PACKET",
            "FIN",
            "FIN_ACK",
            "CLOSE",
            "RESET",
            "COMMIT",
            "GRANT",
            "CREDIT",
            "ATTACH",
            "ATTACHED",
            "STATUS",
            "STATE",
            "SEAL",
            "SYMBOL",
            "PARITY",
            "NEED",
            "FILL",
            "DONE",
            "BIND",
            "BOUND",
            "SOURCE",
            "CODE",
            "MAP",
            "FILL_BYTES",
        ]
        .into_iter()
        .find(|candidate| *candidate == name);
        Self(known.map_or_else(|| Cow::Owned(name.to_owned()), Cow::Borrowed))
    }
}
impl From<String> for Operation {
    fn from(name: String) -> Self {
        name.as_str().into()
    }
}
impl Deref for Operation {
    type Target = str;
    fn deref(&self) -> &str {
        self.as_str()
    }
}
impl PartialEq<&str> for Operation {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}
impl std::fmt::Display for Operation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}
