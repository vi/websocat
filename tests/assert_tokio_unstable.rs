#![cfg(not(tokio_unstable))]
compile_error!("Websocat4's test suite relies on `unhandled_panic = \"shutdown_runtime\"`, which requires `RUSTFLAGS=\"--cfg tokio_unstable\"` ");
