// capnpc emits single-arm method dispatch for interfaces without own methods.
#[allow(clippy::extra_unused_type_parameters, clippy::match_single_binding)]
pub mod sandstorm_capnp {
    include!(concat!(env!("OUT_DIR"), "/sandstorm_capnp.rs"));
}
