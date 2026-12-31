// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    jellyx_os::window_embed::configure_linux_gdk_backend();
    jellyxtv_escritorio_lib::run();
}
