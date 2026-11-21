fn main() {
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
