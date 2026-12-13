fn main() {
    #[cfg(feature = "desktop")]
    {
        println!("cargo:rerun-if-changed=../web/out");
        for file in ["index.html", "_next", "hostnames/_/index.html"] {
            assert!(
                std::path::Path::new("../web/out").join(file).exists(),
                "Missing Next.js export {file}; run npm ci && npm run build in web first"
            );
        }
        tauri_build::build();
    }
}
