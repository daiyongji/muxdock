//! Test renderer only; native identity and editor evidence are not supplied here.
use super::*;
use muxdock_core::MutexExt;
use muxdock_core::vt::shared_screen::SharedScreen;
use muxdock_core::vt::{ScreenBuffer, VtParser};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

pub struct TestTerminal {
    pub screen: Arc<Mutex<ScreenBuffer>>,
    pub feeds: AtomicUsize,
    parser: Mutex<VtParser<SharedScreen>>,
}
impl TestTerminal {
    pub fn new(parser: VtParser<SharedScreen>) -> Arc<Self> {
        Arc::new(Self {
            screen: parser.sink().screen(),
            parser: Mutex::new(parser),
            feeds: AtomicUsize::new(0),
        })
    }
}
impl NativeTerminalOutput for TestTerminal {
    fn feed_output(&self, bytes: &[u8]) {
        self.parser.lock_or_recover().feed(bytes);
        self.feeds.fetch_add(1, Ordering::Relaxed);
    }
    fn resize(
        &self,
        size: ScreenSize,
        resize_pty: &mut dyn FnMut() -> io::Result<()>,
    ) -> io::Result<bool> {
        let parser = self.parser.lock_or_recover();
        resize_pty()?;
        let mut screen = self.screen.lock_or_recover();
        let changed = screen.size() != size;
        if changed {
            screen.resize(size);
        }
        drop(screen);
        drop(parser);
        Ok(changed)
    }
}
