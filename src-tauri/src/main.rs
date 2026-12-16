// Hide the console window on Windows release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .run(tauri::generate_context!())
        .expect("error while running QFO");
}

#[cfg(test)]
mod tests {
    #[test]
    fn config_uses_the_qfo_identifier() {
        let conf = include_str!("../tauri.conf.json");
        assert!(conf.contains("\"identifier\": \"io.github.obamna1234.qfo\""));
    }
}
