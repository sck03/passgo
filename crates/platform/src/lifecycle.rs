//! Only slot transitions take the global lock. File I/O, socket binds,
//! cancellation, and runtime destruction all happen outside it.
use super::*;
use std::sync::Condvar;

enum Slot {
    Idle,
    Transition(u64),
    Running(Arc<Engine>),
}

static SLOT: Mutex<Slot> = Mutex::new(Slot::Idle);
static DRAINED: Condvar = Condvar::new();
static NEXT: AtomicU64 = AtomicU64::new(1);

pub(super) struct Lease(u64);

impl Lease {
    pub(super) fn reserve() -> Result<Self, isize> {
        let mut slot = SLOT.lock().map_err(|_| ERROR)?;
        if !matches!(*slot, Slot::Idle) || profile::fetching() {
            return Err(BUSY);
        }
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        if id == 0 || id > isize::MAX as u64 {
            return Err(ERROR);
        }
        *slot = Slot::Transition(id);
        Ok(Self(id))
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        if let Ok(mut slot) = SLOT.lock()
            && matches!(*slot, Slot::Transition(id) if id == self.0)
        {
            *slot = Slot::Idle;
            DRAINED.notify_all();
        }
    }
}

pub(super) fn publish(engine: Engine) -> isize {
    let id = engine.lease.0;
    let Ok(mut slot) = SLOT.lock() else {
        return ERROR;
    };
    if !matches!(*slot, Slot::Transition(key) if key == id) || engine.cancel.is_cancelled() {
        return ERROR;
    }
    *slot = Slot::Running(Arc::new(engine));
    id as isize
}

pub(super) fn engine(id: u64) -> Option<Arc<Engine>> {
    match &*SLOT.lock().ok()? {
        Slot::Running(e) if e.lease.0 == id && !e.cancel.is_cancelled() => Some(e.clone()),
        _ => None,
    }
}

pub(super) fn attempt(id: u64) -> Option<u64> {
    match &*SLOT.lock().ok()? {
        Slot::Running(e) if e.lease.0 == id => Some(e.attempt),
        _ => None,
    }
}

pub(super) fn for_fetch() -> Result<Option<Arc<Engine>>, isize> {
    match &*SLOT.lock().map_err(|_| ERROR)? {
        Slot::Idle => Ok(None),
        Slot::Running(e) if !e.cancel.is_cancelled() => Ok(Some(e.clone())),
        _ => Err(BUSY),
    }
}

pub(super) fn stop(id: u64, timeout: Duration) -> isize {
    let engine = {
        let Ok(mut slot) = SLOT.lock() else {
            return ERROR;
        };
        match &*slot {
            Slot::Running(e) if e.lease.0 == id => {}
            Slot::Transition(key) if *key == id => return BUSY,
            _ => return ERROR,
        }
        let Slot::Running(e) = std::mem::replace(&mut *slot, Slot::Transition(id)) else {
            unreachable!()
        };
        e
    };
    engine.cancel.cancel();
    engine.client.cancellation().cancel();
    // An outstanding ABI call can hold the last reference after our timeout.
    // Its drop will finish the transition without another stop or a reaper.
    drop(engine);
    let Ok(slot) = SLOT.lock() else { return ERROR };
    match DRAINED.wait_timeout_while(
        slot,
        timeout,
        |s| matches!(*s, Slot::Transition(key) if key == id),
    ) {
        Ok((slot, _)) if matches!(*slot, Slot::Transition(key) if key == id) => BUSY,
        Ok(_) => 0,
        Err(_) => ERROR,
    }
}

#[cfg(test)]
pub(super) fn idle() -> bool {
    matches!(*SLOT.lock().expect("engine slot"), Slot::Idle)
}
