//! `knobhub-agent.exe`: the background program that links the knob to this PC.
//! It has no window. It logs to `pc_agent.log` in its folder.
#![windows_subsystem = "windows"]

fn main() {
    knobhub_agent::agent::run();
}
