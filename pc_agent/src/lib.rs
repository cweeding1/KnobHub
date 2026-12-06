//! KnobHub's PC side: the agent that links the knob to this PC over USB, and
//! the `knobhub` command-line tool.
pub mod agent;
pub mod avatars;
pub mod cli;
pub mod discord;
pub mod gpu;
pub mod http;
pub mod link;
pub mod lock;
pub mod log;
pub mod mixer;
pub mod ovl;
pub mod paths;
pub mod shots;
pub mod stats;
pub mod temps;
