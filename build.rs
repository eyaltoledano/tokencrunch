fn main() {
    #[cfg(target_os = "macos")]
    {
        // Static `ort-sys` CoreML objects reference `___isPlatformVersionAtLeast`, which lives in
        // clang's `libclang_rt.osx.a`. Under release LTO, rustc doesn't always link it implicitly.
        if let Ok(out) = std::process::Command::new("clang")
            .arg("--print-resource-dir")
            .output()
        {
            if out.status.success() {
                let dir = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !dir.is_empty() {
                    println!("cargo:rustc-link-search=native={dir}/lib/darwin");
                    println!("cargo:rustc-link-lib=static=clang_rt.osx");
                }
            }
        }
    }
}
