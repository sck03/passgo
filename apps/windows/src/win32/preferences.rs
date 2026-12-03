//! Two local presentation preferences. No routes, credentials or daemon settings live here.
use super::wide;
use windows_sys::Win32::{Foundation::ERROR_SUCCESS, System::Registry::*};
const KEY: &str = r"Software\PassGo\Desktop";
pub(super) struct Preferences {
    pub connections_tab: bool,
    pub appearance: u32,
    ephemeral: bool,
}
fn dword(key: &str, name: &str) -> Option<u32> {
    let mut value = 0u32;
    let mut size = 4;
    let result = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            wide(key).as_ptr(),
            wide(name).as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&mut value as *mut u32).cast(),
            &mut size,
        )
    };
    (result == ERROR_SUCCESS && size == 4).then_some(value)
}
impl Preferences {
    pub fn load(ephemeral: bool) -> Self {
        let flags = if ephemeral {
            0
        } else {
            dword(KEY, "Appearance").unwrap_or(0)
        };
        Self {
            connections_tab: flags & 1 == 0,
            appearance: (flags >> 1).min(2),
            ephemeral,
        }
    }
    pub fn save(&self) -> bool {
        if self.ephemeral {
            return true;
        }
        let flags = u32::from(!self.connections_tab) | (self.appearance << 1);
        unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                wide(KEY).as_ptr(),
                wide("Appearance").as_ptr(),
                REG_DWORD,
                (&flags as *const u32).cast(),
                4,
            ) == ERROR_SUCCESS
        }
    }
    pub fn dark(&self) -> bool {
        match self.appearance {
            1 => false,
            2 => true,
            _ => {
                dword(
                    r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
                    "AppsUseLightTheme",
                ) == Some(0)
            }
        }
    }
    pub fn theme_label(&self) -> &'static str {
        ["主题 · 跟随系统", "主题 · 浅色", "主题 · 深色"][self.appearance as usize]
    }
}
