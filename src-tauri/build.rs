use std::hash::{BuildHasher, Hasher, RandomState};

/// Build-time env keys forwarded from `.env` (or the shell) into `rustc`'s
/// environment so `option_env!` in the main crate picks them up.
const BUILD_ENV_KEYS: &[&str] = &["YAMINABE_AZURE_CLIENT_ID", "YAMINABE_GOOGLE_CLIENT_ID"];

/// Google's OAuth client. The secret is kept out of `BUILD_ENV_KEYS`, as
/// `option_env!` would put it into the app as plain text.
const GOOGLE_KEYS: [&str; 2] = ["YAMINABE_GOOGLE_CLIENT_ID", "YAMINABE_GOOGLE_CLIENT_SECRET"];

/// Write the Google client's masked secret for `cloud/google.rs` to include, or
/// `None` if neither the ID nor the secret is set. Anything else that cannot work
/// stops the build.
fn write_google_secret() {
    // A secret that is not set reaches a build on GitHub as an empty value.
    let [id, secret] = GOOGLE_KEYS.map(|key| {
        println!("cargo:rerun-if-env-changed={key}");
        std::env::var(key).ok().filter(|value| !value.is_empty())
    });
    let code = match (id, secret) {
        (None, None) => "None".to_string(),
        (Some(id), Some(secret)) => {
            let plain = |value: &str| value.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
            assert!(
                plain(&id) && id.ends_with(".apps.googleusercontent.com"),
                "YAMINABE_GOOGLE_CLIENT_ID is not a Google client ID (it ends with .apps.googleusercontent.com)"
            );
            assert!(plain(&secret), "YAMINABE_GOOGLE_CLIENT_SECRET has characters that a Google client secret never has");
            format!("Some(&{:?})", masked(&secret))
        }
        _ => panic!("set both {} and {}, or neither", GOOGLE_KEYS[0], GOOGLE_KEYS[1]),
    };
    let out = std::path::Path::new(&std::env::var("OUT_DIR").unwrap()).join("google_secret.rs");
    std::fs::write(out, code).expect("write the Google secret");
}

/// Each byte XORed with a random one, next to that one.
fn masked(value: &str) -> Vec<(u8, u8)> {
    let random = || RandomState::new().build_hasher().finish() as u8;
    value.bytes().map(|byte| (byte, random())).map(|(byte, key)| (byte ^ key, key)).collect()
}

fn main() {
    // Watch both common .env locations unconditionally so cargo re-runs
    // build.rs when a file is created (cargo treats missing paths as
    // "rerun when this appears"). Without this, a first build without
    // .env caches "no env var" and never re-checks.
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| ".".into());
    println!("cargo:rerun-if-changed={manifest_dir}/.env");
    println!("cargo:rerun-if-changed={manifest_dir}/../.env");

    dotenvy::dotenv().ok();

    for key in BUILD_ENV_KEYS {
        println!("cargo:rerun-if-env-changed={key}");
        if let Ok(value) = std::env::var(key) {
            println!("cargo:rustc-env={key}={value}");
        }
    }
    write_google_secret();
    tauri_build::build()
}
