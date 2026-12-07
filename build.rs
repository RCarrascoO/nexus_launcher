fn main() {
    slint_build::compile("ui/app_window.slint").expect("Failed to compile Slint UI definition");

    #[cfg(target_os = "windows")]
    {
        let mut resource = winresource::WindowsResource::new();
        resource.set_icon("assets/nexus-logo.ico");
        resource
            .compile()
            .expect("Failed to embed Windows application icon");
    }
}
