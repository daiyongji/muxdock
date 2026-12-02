//! A parser sink and renderer share one screen; constructing this adapter does
//! not clone screen contents or reset a parser. It exposes no input writer.
use super::{ScreenBuffer, VtSink};
use std::sync::{Arc, Mutex};

#[derive(Clone)]
pub struct SharedScreen {
    screen: Arc<Mutex<ScreenBuffer>>,
}

impl SharedScreen {
    #[must_use]
    pub fn new(screen: Arc<Mutex<ScreenBuffer>>) -> Self {
        Self { screen }
    }

    #[must_use]
    pub fn screen(&self) -> Arc<Mutex<ScreenBuffer>> {
        Arc::clone(&self.screen)
    }
}

impl VtSink for SharedScreen {
    fn print(&mut self, cp: char) {
        if let Ok(mut s) = self.screen.lock() {
            s.print(cp);
        }
    }
    fn execute(&mut self, c0: u8) {
        if let Ok(mut s) = self.screen.lock() {
            s.execute(c0);
        }
    }
    fn csi_dispatch(&mut self, final_byte: u8, params: &[u16], intermediates: &[u8]) {
        if let Ok(mut s) = self.screen.lock() {
            s.csi_dispatch(final_byte, params, intermediates);
        }
    }
    fn esc_dispatch(&mut self, final_byte: u8, intermediates: &[u8]) {
        if let Ok(mut s) = self.screen.lock() {
            s.esc_dispatch(final_byte, intermediates);
        }
    }
    fn osc_dispatch(&mut self, data: &str, bel_terminated: bool) {
        if let Ok(mut s) = self.screen.lock() {
            s.osc_dispatch(data, bel_terminated);
        }
    }
}
