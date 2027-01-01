fn main() {
    // Older ones have CVE-2023-4863.
    for (library, version) in [("libarchive", "3.7"), ("libwebpdecoder", "1.3.2")] {
        if let Err(error) = pkg_config::Config::new().atleast_version(version).probe(library) {
            panic!("scout-preview needs {library}: {error}");
        }
    }
}
