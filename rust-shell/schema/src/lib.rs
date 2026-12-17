// capnpc emits single-arm method dispatch for interfaces without own methods.
#[allow(clippy::extra_unused_type_parameters, clippy::match_single_binding)]
pub mod sandstorm_capnp {
    include!(concat!(env!("OUT_DIR"), "/sandstorm_capnp.rs"));
}

// capnpc 0.25 emits an unused generic parameter in annotation introspection.
#[allow(clippy::extra_unused_type_parameters)]
pub mod shell_capnp {
    include!(concat!(env!("OUT_DIR"), "/shell_capnp.rs"));
}
pub mod fixture_capnp {
    include!(concat!(env!("OUT_DIR"), "/fixture_capnp.rs"));
}
