//! Explicit, versioned IP-only exceptions. Never derived from live DNS or core rules.
use super::{BYPASS4, BYPASS6, addresses, examples, rule};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub(super) struct Destinations {
    v4: Vec<String>,
    v6: Vec<String>,
    digest: String,
    pub objects: String,
    pub rules: String,
}
impl Destinations {
    pub fn parse(entries: &[String]) -> crate::Result<Self> {
        let (v4, v6) = addresses(entries)?;
        let digest = hex::encode(Sha256::digest(format!(
            "v1\n{}\n{}",
            v4.join(","),
            v6.join(",")
        )));
        let mut objects = String::new();
        let mut rules = String::new();
        for (family, field, set) in [(4, "ip", &v4), (6, "ip6", &v6)] {
            if set.is_empty() {
                continue;
            }
            objects += &format!(
                "    set direct{family} {{\n        type ipv{family}_addr\n        flags interval\n        elements = {{ {} }}\n    }}\n    counter pg_direct{family} {{\n    }}\n",
                set.join(", ")
            );
            rules += &format!(
                "        {field} daddr @direct{family} counter name pg_direct{family} return\n"
            );
        }
        let (reserved4, reserved6) = addresses(BYPASS4.iter().chain(BYPASS6))?;
        rules += &rule("ip daddr", &reserved4, "return");
        rules += &rule("ip6 daddr", &reserved6, "return");
        Ok(Self {
            v4,
            v6,
            digest,
            objects,
            rules,
        })
    }
    pub fn summary(&self) -> String {
        format!(
            "{}（归并后 IPv4 {} 项、IPv6 {} 项；版本 {}）",
            examples(&[&self.v4, &self.v6]),
            self.v4.len(),
            self.v6.len(),
            &self.digest[..12]
        )
    }
    pub fn metadata(&self) -> Value {
        json!({"source":"uci:bypass_destination","version":1,"sha256":self.digest,"ipv4":self.v4.len(),"ipv6":self.v6.len()})
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn equivalent_sets_share_a_revision_and_builtin_exceptions_are_not_charged() {
        let a = Destinations::parse(&["192.0.2.1".into(), "192.0.2.0".into()]).expect("pair");
        let b = Destinations::parse(&["192.0.2.0/31".into()]).expect("network");
        assert_eq!(a.metadata(), b.metadata());
        assert_eq!(a.objects, b.objects);
        assert_eq!(a.rules.matches("counter name").count(), 1);
        assert!(!a.objects.contains("direct6"));
        assert!(Destinations::parse(&[]).expect("none").objects.is_empty());
        assert!(Destinations::parse(&["example.invalid".into()]).is_err());
    }
}
