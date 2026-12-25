fn main() {
    if let Err(error) = pkg_config::Config::new().atleast_version("3.7").probe("libarchive") {
        panic!("scout-preview needs libarchive: {error}");
    }
}
