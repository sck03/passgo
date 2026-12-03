use std::{ffi::c_void, io, ptr};
use tokio::sync::mpsc;
use windows_sys::Win32::{
    Foundation::HANDLE, NetworkManagement::IpHelper::*, Networking::WinSock::AF_UNSPEC,
};

type Signal = mpsc::Sender<()>;
struct Registration {
    handle: usize,
    sender: Option<Box<Signal>>,
}
impl Registration {
    fn new(
        sender: Signal,
        register: impl FnOnce(*const c_void, *mut HANDLE) -> u32,
    ) -> io::Result<Self> {
        let sender = Box::new(sender);
        let mut handle = ptr::null_mut();
        let status = register(ptr::from_ref(sender.as_ref()).cast(), &mut handle);
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        Ok(Self {
            handle: handle as usize,
            sender: Some(sender),
        })
    }
}
impl Drop for Registration {
    fn drop(&mut self) {
        // Drop runs on the owner, never in a callback. Cancellation waits for callbacks.
        // If the OS fails to detach, the callback context must remain valid.
        if unsafe { CancelMibChangeNotify2(self.handle as HANDLE) } != 0 {
            std::mem::forget(self.sender.take());
        }
    }
}
unsafe extern "system" fn address_changed(
    context: *const c_void,
    _: *const MIB_UNICASTIPADDRESS_ROW,
    _: MIB_NOTIFICATION_TYPE,
) {
    // Registration owns this stable Box until cancellation has completed.
    let sender = unsafe { &*context.cast::<Signal>() };
    let _ = sender.try_send(());
}
unsafe extern "system" fn route_changed(
    context: *const c_void,
    row: *const MIB_IPFORWARD_ROW2,
    _: MIB_NOTIFICATION_TYPE,
) {
    // Windows lends the row for the callback only. Keep no pointer or address.
    if !row.is_null() && unsafe { (*row).DestinationPrefix.PrefixLength } == 0 {
        let _ = unsafe { &*context.cast::<Signal>() }.try_send(());
    }
}
pub struct Source {
    _address: Registration,
    _route: Registration,
    receiver: mpsc::Receiver<()>,
}
impl Source {
    pub fn new() -> io::Result<Self> {
        let (tx, receiver) = mpsc::channel(1);
        let address = Registration::new(tx.clone(), |ctx, handle| unsafe {
            NotifyUnicastIpAddressChange(AF_UNSPEC, Some(address_changed), ctx, false, handle)
        })?;
        let route = Registration::new(tx, |ctx, handle| unsafe {
            NotifyRouteChange2(AF_UNSPEC, Some(route_changed), ctx, false, handle)
        })?;
        Ok(Self {
            _address: address,
            _route: route,
            receiver,
        })
    }
    pub async fn next(&mut self) -> io::Result<()> {
        self.receiver
            .recv()
            .await
            .ok_or(io::ErrorKind::BrokenPipe.into())
    }
}
