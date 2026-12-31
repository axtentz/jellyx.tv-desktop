fn main() {
    const TELEMETRY_VARS: [&str; 4] = [
        "JELLYXTV_DEBUG_TELEMETRY_ENABLED",
        "JELLYXTV_DEBUG_TELEMETRY_URL",
        "JELLYXTV_DEBUG_KEY_ID",
        "JELLYXTV_DEBUG_SECRET",
    ];

    for var in TELEMETRY_VARS {
        println!("cargo:rerun-if-env-changed={var}");
    }

    let is_debug = std::env::var("PROFILE")
        .map(|p| p == "debug")
        .unwrap_or(false);
    let explicitly_enabled = std::env::var("JELLYXTV_DEBUG_TELEMETRY_ENABLED")
        .map(|v| {
            let trimmed = v.trim().to_ascii_lowercase();
            matches!(trimmed.as_str(), "1" | "true" | "yes")
        })
        .unwrap_or(false);

    if is_debug || explicitly_enabled {
        for var in TELEMETRY_VARS {
            if let Ok(val) = std::env::var(var) {
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    println!("cargo:rustc-env={var}={trimmed}");
                }
            }
        }
    }

    tauri_build::build();
}
