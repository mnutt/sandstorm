fn main() {
    // Keep canonical backend types separate from the browser-shell protocol.
    let schemas = [
        "backend",
        "supervisor",
        "grain",
        "package",
        "activity",
        "identity",
        "powerbox",
        "ip",
        "api-session",
        "web-session",
        "util",
    ];
    let mut compiler = capnpc::CompilerCommand::new();
    compiler
        .src_prefix("../../src/sandstorm")
        .src_prefix("../../deps/capnproto/c++/src/capnp")
        .import_path("../../deps/capnproto/c++/src")
        .default_parent_module(vec!["sandstorm_capnp".into()]);
    let mut modules = String::new();
    for name in schemas.into_iter().chain(std::iter::once("persistent")) {
        let path = if name == "persistent" {
            format!("../../deps/capnproto/c++/src/capnp/{name}.capnp")
        } else {
            format!("../../src/sandstorm/{name}.capnp")
        };
        println!("cargo:rerun-if-changed={path}");
        compiler.file(path);
        let output = if name == "persistent" {
            "capnp/persistent"
        } else {
            name
        };
        let output = output.replace('-', "_");
        let module = name.replace('-', "_");
        modules.push_str(&format!("pub mod {module}_capnp {{ include!(concat!(env!(\"OUT_DIR\"), \"/{output}_capnp.rs\")); }}\n"));
    }
    compiler.run().expect("compile canonical backend schemas");
    // capnpc 0.25 normalizes annotation/type names into the same module name.
    // These two annotations collide with CategoryInfo and Persistent. Rename
    // only their generated annotation modules, guarded by their canonical IDs.
    // Neither annotation is used by the backend schemas; wire types stay intact.
    for (file, name, id) in [
        ("package_capnp.rs", "category_info", "8d51dd236606d205"),
        (
            "capnp/persistent_capnp.rs",
            "persistent",
            "f622595091cafb67",
        ),
    ] {
        let path = std::path::Path::new(&std::env::var("OUT_DIR").unwrap()).join(file);
        let source = std::fs::read_to_string(&path).unwrap();
        let needle = format!("pub mod {name} {{\n    pub const ID: u64 = 0x{id};");
        assert_eq!(
            source.matches(&needle).count(),
            1,
            "review capnpc annotation workaround"
        );
        std::fs::write(
            path,
            source.replace(
                &needle,
                &format!("pub mod {name}_annotation {{\n    pub const ID: u64 = 0x{id};"),
            ),
        )
        .unwrap();
    }
    std::fs::write(
        std::path::Path::new(&std::env::var("OUT_DIR").unwrap()).join("sandstorm_capnp.rs"),
        modules,
    )
    .unwrap();
    println!("cargo:rerun-if-changed=../../src/sandstorm/tls.capnp");
    capnpc::CompilerCommand::new()
        .src_prefix("../../src/sandstorm")
        .file("../../src/sandstorm/tls.capnp")
        .run()
        .expect("compile private TLS schema");
    println!("cargo:rerun-if-changed=../schema/shell.capnp");
    println!("cargo:rerun-if-changed=../schema/fixture.capnp");
    capnpc::CompilerCommand::new()
        .src_prefix("../schema")
        .file("../schema/shell.capnp")
        .file("../schema/fixture.capnp")
        .run()
        .expect("compile shell schema (install the capnp compiler)");
}
