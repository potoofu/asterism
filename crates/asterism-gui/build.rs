//! Packs the files in `data` into the program, like embedded resources in C#.

fn main() {
    glib_build_tools::compile_resources(
        &["data"],
        "data/asterism.gresource.xml",
        "asterism.gresource",
    );
}
