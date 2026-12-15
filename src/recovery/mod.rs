//! File recovery: getting back what an agent removed or overwrote.
//!
//! - snapshot: at session start, a copy of every file git can't give back;
//!   its index is also the record of what existed before the session
//! - trash: deletes the guard allowed only as "move to trash"
//! - restore: `den restore` from either
//!
//! Uses: session. Used by: guard (trash, snapshot index), agent.

pub mod restore;
pub mod snapshot;
pub mod trash;
