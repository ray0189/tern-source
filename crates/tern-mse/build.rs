fn main() {
    // Emits the link flags for libgstmse-1.0 (gst-plugins-bad).
    if let Err(e) = pkg_config::Config::new().atleast_version("1.24").probe("gstreamer-mse-1.0") {
        panic!("tern-mse needs GStreamer's MSE library (gstreamer-mse-1.0 >= 1.24): {e}");
    }
}
