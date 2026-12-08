#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod backend;
mod catalog;
mod commands;
mod defaults;
mod keys;
mod memory_view;

fn main() {
    commands::run_app();
}
