fn main() {
    // The system it is built for; the exe files can also be built on Linux.
    if std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "windows") {
        winresource::WindowsResource::new()
            .set_icon("ui/icons/app.ico")
            .compile()
            .expect("cannot embed the icon");
    }

    // For OpenH264. Windows has none, so it comes along.
    println!("cargo:rerun-if-env-changed=STATIC_STDCXX");
    let target = |what: &str| std::env::var(format!("CARGO_CFG_TARGET_{what}")).unwrap_or_default();
    let library = match (target("OS").as_str(), target("ENV").as_str()) {
        // With what it needs itself, as Rust leaves out the usual libraries.
        ("windows", "gnu") => {
            "-Wl,-Bstatic,--start-group,-lstdc++,-lgcc,-lgcc_eh,-lmingw32,-lmingwex,-lmsvcrt,\
             -lkernel32,--end-group,-Bdynamic"
        }
        ("linux", _) if std::env::var_os("STATIC_STDCXX").is_some() => {
            "-Wl,-Bstatic,-lstdc++,-Bdynamic"
        }
        ("linux", _) => "-lstdc++",
        ("macos", _) => "-lc++",
        _ => "",
    };
    // As an argument, it comes after what needs it.
    if !library.is_empty() {
        println!("cargo:rustc-link-arg={library}");
    }

    let config = slint_build::CompilerConfiguration::new().with_style("fluent-dark".into());
    slint_build::compile_with_config("ui/app.slint", config).expect("UI does not compile");
}
