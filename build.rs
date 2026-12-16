fn main() {
    println!("cargo:rerun-if-env-changed=HOTDOG_ARM_SYSROOT");
    if std::env::var("TARGET").unwrap() == "aarch64-unknown-linux-gnu" {
        if let Ok(dir) = std::env::var("HOTDOG_ARM_SYSROOT") {
            for file in ["Scrt1.o", "crti.o", "crtn.o", "libld.so"] {
                println!("cargo:rustc-link-arg={dir}/{file}");
            }
            println!("cargo:rustc-link-arg=--dynamic-linker=/lib/ld-linux-aarch64.so.1");
        }
    }
}
