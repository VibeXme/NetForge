fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    let mut r = winresource::WindowsResource::new();
    r.set_icon("assets/icon.ico").set("ProductName", "NetForge").set("FileDescription", "NetForge");
    r.compile().expect("the icon couldn't be added");
}
