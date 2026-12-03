use crate::{Error, Result, checked_add};
mod contract;
pub use contract::{Class, Contract};

pub struct Credit {
    pub sent: u64,
    pub granted: u64,
}
impl Credit {
    pub fn new(granted: u64) -> Result<Self> {
        if granted == 0 || granted > crate::MAX_COUNTER {
            return Err(Error::Protocol);
        }
        Ok(Self { sent: 0, granted })
    }
    pub fn grant(&mut self, n: u64) -> Result<()> {
        if n < self.granted || n > crate::MAX_COUNTER {
            return Err(Error::Offset);
        }
        self.granted = n;
        Ok(())
    }
    pub fn available(&self) -> usize {
        self.granted
            .saturating_sub(self.sent)
            .min(usize::MAX as u64) as usize
    }
    pub fn spend(&mut self, n: usize) -> Result<u64> {
        let start = self.sent;
        let end = checked_add(start, n)?;
        if end > self.granted {
            return Err(Error::Limit);
        }
        self.sent = end;
        Ok(start)
    }
}
