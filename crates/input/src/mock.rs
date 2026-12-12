//! In-memory platform for tests: the test holds the "OS side" of every
//! channel and can play the user (cross an edge, type, copy text) and see
//! exactly what would have been injected.

use std::sync::{Arc, Mutex};

use tokio::sync::mpsc;

use crate::backend::*;
use crate::layout::Desktop;

/// The OS end of one facility: commands from the agent, events to it.
pub type OsSide<C, E> = (mpsc::Receiver<C>, mpsc::Sender<E>);
/// The agent end of one facility.
type AgentSide<C, E> = (mpsc::Sender<C>, mpsc::Receiver<E>);

/// The OS side of the mock, shared with the test.
#[derive(Default)]
pub struct MockOs {
    pub capture: Mutex<Option<OsSide<CaptureCmd, CaptureEvent>>>,
    pub inject: Mutex<Option<OsSide<InjectCmd, InjectEvent>>>,
    pub clipboard: Mutex<Option<OsSide<ClipboardCmd, ClipboardEvent>>>,
}

impl MockOs {
    /// Take the OS end of a facility once the agent has started it.
    pub async fn take<C, E>(slot: &Mutex<Option<OsSide<C, E>>>) -> OsSide<C, E> {
        loop {
            if let Some(side) = slot.lock().unwrap_or_else(|e| e.into_inner()).take() {
                return side;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }
}

pub struct MockPlatform {
    pub desktop: Desktop,
    pub os: Arc<MockOs>,
}

impl MockPlatform {
    pub fn new(desktop: Desktop) -> (Self, Arc<MockOs>) {
        let os = Arc::new(MockOs::default());
        (
            Self {
                desktop,
                os: os.clone(),
            },
            os,
        )
    }
}

fn pair<C, E>() -> (AgentSide<C, E>, OsSide<C, E>) {
    let (ctx, crx) = mpsc::channel(CHANNEL_CAPACITY);
    let (etx, erx) = mpsc::channel(CHANNEL_CAPACITY);
    ((ctx, erx), (crx, etx))
}

impl Platform for MockPlatform {
    fn name(&self) -> &'static str {
        "mock"
    }
    fn displays(&self) -> Result<Desktop, InputError> {
        Ok(self.desktop.clone())
    }
    fn start_capture(&self) -> Result<CaptureHandle, InputError> {
        let ((cmd, events), os) = pair();
        *self.os.capture.lock().unwrap_or_else(|e| e.into_inner()) = Some(os);
        Ok(CaptureHandle { cmd, events })
    }
    fn start_inject(&self) -> Result<InjectHandle, InputError> {
        let ((cmd, events), os) = pair();
        let _ = os.1.try_send(InjectEvent::Ready { absolute: true });
        *self.os.inject.lock().unwrap_or_else(|e| e.into_inner()) = Some(os);
        Ok(InjectHandle { cmd, events })
    }
    fn start_clipboard(&self) -> Result<ClipboardHandle, InputError> {
        let ((cmd, events), os) = pair();
        let _ = os.1.try_send(ClipboardEvent::Ready);
        *self.os.clipboard.lock().unwrap_or_else(|e| e.into_inner()) = Some(os);
        Ok(ClipboardHandle { cmd, events })
    }
}
