fn main() {
    let proto = "../../proto/harn.proto";
    println!("cargo:rerun-if-changed={proto}");
    if let Err(err) = prost_build::compile_protos(&[proto], &["../../proto"]) {
        panic!(
            "compile protobuf: protoc is required to build harn-protocol: {err}. \
             Install it with `sudo apt-get install protobuf-compiler`."
        );
    }
}
