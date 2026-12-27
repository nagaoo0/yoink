fn main() {
    println!("cargo:rerun-if-changed=assets/yoink.ico");
    let mut resource = winresource::WindowsResource::new();
    resource.set_icon_with_id("assets/yoink.ico", "1");
    resource.compile().expect("the icon could not be built in");
}
