//! What the adapter needs from the system that Unix and Windows give differently: where its
//! messaging tool reaches it, what tells it to end, and the agent's processes held together.

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
pub(super) use unix::{Contained, Ending, Own, ToolListener, ToolWrite};
#[cfg(windows)]
pub(super) use windows::{Contained, Ending, Own, PrivatePipe, ToolListener, ToolWrite};
