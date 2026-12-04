fn main() {
    // The Progression emblem as the .exe icon (Explorer, taskbar, Start menu).
    #[cfg(windows)]
    {
        println!("cargo:rerun-if-changed=assets/progressionupdticon.ico");
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/progressionupdticon.ico");
        res.compile().expect("embedding the Windows icon");
    }
}
