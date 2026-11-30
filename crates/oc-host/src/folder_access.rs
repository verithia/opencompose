//! Reading folders that may hold a read for minutes.
//!
//! A directory read is a system call with no timeout. A folder the operating
//! system guards holds it until the user answers a consent prompt, and a
//! folder a file provider has to fetch holds it until the fetch ends. The
//! plugin and sound scans share these tools so either case costs one folder,
//! says what it is waiting for, and never freezes the thread that asked:
//!
//! - [`guarded_area`] names the locations the system asks about.
//! - [`DirectoryReader`] lists one directory with a deadline.
//! - [`Gate`] asks about each guarded folder once and tells every reader
//!   whether it may read the folder yet.

mod gate;
mod guard;
mod reader;

pub use gate::{Access, Classify, Gate, Listener, Probe, gate};
pub use guard::{GuardedArea, guarded_area, is_refusal};
pub use reader::{DIRECTORY_BUDGET, DirectoryReader, ReadDirectory, WAIT_NOTICE, Wait};
