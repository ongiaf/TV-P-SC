fn main() {
    #[cfg(windows)]
    {
        println!("cargo:rerun-if-changed=icons/tvpsc.ico");
        winresource::WindowsResource::new()
            .set("ProductName", "TV[P]SC")
            .set("FileDescription", "TV[P]SC")
            .set_icon("icons/tvpsc.ico")
            .compile()
            .expect("compile TV[P]SC Windows resources");
    }
}
