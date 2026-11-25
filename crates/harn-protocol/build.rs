fn main() {
    let proto = "../../proto/harn.proto";
    println!("cargo:rerun-if-changed={proto}");
    let mut config = prost_build::Config::new();
    config.skip_debug([".harn.v1.AcpMcpServer"]);
    if let Err(err) = config.compile_protos(&[proto], &["../../proto"]) {
        panic!(
            "compile protobuf: protoc is required to build harn-protocol: {err}. \
             Install it with `sudo apt-get install protobuf-compiler`."
        );
    }
}
