// Sin ventana de consola en Windows en release. NO QUITAR.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    gz_drop_lib::run()
}
