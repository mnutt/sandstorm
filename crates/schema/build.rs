fn main() {
    println!("cargo:rerun-if-changed=shell.capnp");
    println!("cargo:rerun-if-changed=fixture.capnp");
    capnpc::CompilerCommand::new()
        .file("shell.capnp")
        .file("fixture.capnp")
        .run()
        .expect("compile shell schema (install the capnp compiler)");
}
