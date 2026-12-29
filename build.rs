// Compiles data/resources.gresource.xml (the stylesheet and icons) into the binary.
fn main() {
    glib_build_tools::compile_resources(&["data"], "data/resources.gresource.xml", "drive.gresource");
}
