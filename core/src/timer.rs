//! Short waits that are really short. Windows wakes a sleeping program only every ~15.6 ms,
//! so a wait of 8 ms takes up to 16 and one of 16 up to 31. While a live agent window is
//! open, the daemon and the TUI ask for 1 ms; otherwise they don't, as it costs power.

/// Asks for 1 ms waits while it is on. Dropping it turns it off.
#[derive(Debug, Default)]
pub struct FineTimer {
    on: bool,
}

impl FineTimer {
    pub fn set(&mut self, on: bool) {
        if self.on == on {
            return;
        }
        self.on = on;
        #[cfg(windows)]
        // SAFETY: plain calls with no pointers; each begin gets its one end.
        unsafe {
            use windows_sys::Win32::Media::{timeBeginPeriod, timeEndPeriod};
            if on {
                timeBeginPeriod(1);
            } else {
                timeEndPeriod(1);
            }
        }
    }
}

impl Drop for FineTimer {
    fn drop(&mut self) {
        self.set(false);
    }
}
