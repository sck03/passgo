use crate::{Error, Kind, Result, wire::Value as V};

#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    serde::Serialize,
    serde::Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum Class {
    Bulk,
    #[default]
    Normal,
    Interactive,
}
impl Class {
    pub fn text(self) -> &'static str {
        match self {
            Self::Bulk => "bulk",
            Self::Normal => "normal",
            Self::Interactive => "interactive",
        }
    }
    fn parse(s: &str) -> Result<Self> {
        match s {
            "bulk" => Ok(Self::Bulk),
            "normal" => Ok(Self::Normal),
            "interactive" => Ok(Self::Interactive),
            _ => Err(Error::Protocol),
        }
    }
}

/// Both endpoints' local queue limits, in wire order (client, server).
#[derive(Clone, Copy, Debug)]
pub struct Contract {
    pub class: Class,
    pub age_ms: [u64; 2],
    pub bytes: [usize; 2],
}
impl Contract {
    pub fn new(class: Class, age_ms: u64, window: usize) -> Self {
        Self {
            class,
            age_ms: [age_ms; 2],
            bytes: [window; 2],
        }
    }
    pub fn encode(self) -> V {
        V::A(vec![
            V::from(self.class.text()),
            V::from(if self.age_ms[0] == 0 {
                "ordinary"
            } else {
                "bounded-age"
            }),
            V::U(self.age_ms[0]),
            V::U(self.age_ms[1]),
            V::U(self.bytes[0] as u64),
            V::U(self.bytes[1] as u64),
        ])
    }
    pub fn decode(v: &V, kind: Kind) -> Result<Self> {
        let c = v.a()?;
        if c.len() != 6 {
            return Err(Error::Protocol);
        }
        let age_ms = [c[2].u()?, c[3].u()?];
        match c[1].t()? {
            "ordinary" if age_ms == [0, 0] => {}
            "bounded-age"
                if kind == Kind::Udp
                    && age_ms.iter().all(|n| *n > 0 && *n <= crate::MAX_COUNTER) => {}
            _ => return Err(Error::Protocol),
        }
        let mut bytes = [0; 2];
        for (index, limit) in bytes.iter_mut().enumerate() {
            let n = c[index + 4].u()?;
            if !(4096..=crate::MAX_COUNTER).contains(&n) {
                return Err(Error::Limit);
            }
            *limit = usize::try_from(n).map_err(|_| Error::Limit)?;
        }
        Ok(Self {
            class: Class::parse(c[0].t()?)?,
            age_ms,
            bytes,
        })
    }
    pub fn tighten(self, window: usize) -> Self {
        Self {
            class: self.class,
            age_ms: self.age_ms.map(|n| n.min(10_000)),
            bytes: self.bytes.map(|n| n.min(window)),
        }
    }
    pub fn validate_accept(self, offer: Self, window: usize) -> Result<()> {
        if self.class > offer.class
            || (self.age_ms[0] == 0) != (offer.age_ms[0] == 0)
            || (0..2).any(|i| {
                self.age_ms[i] > offer.age_ms[i]
                    || self.bytes[i] > offer.bytes[i]
                    || self.bytes[i] < window
            })
        {
            return Err(Error::Protocol);
        }
        Ok(())
    }
}
