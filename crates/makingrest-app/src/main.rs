#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod backend;
mod catalog;
mod claude_setup;
mod commands;
mod defaults;
mod diagnostics;
mod keys;
mod memory_view;
mod menu_ai;
mod menu_check;
mod readiness;
mod run_interview;
mod updater;

fn main() {
    commands::run_app();
}
