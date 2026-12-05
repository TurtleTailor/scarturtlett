fn main() {
    println!("cargo:rustc-link-arg-cdylib=/DELAYLOAD:scarturtlett-probe-delayed.dll");
    println!("cargo:rustc-link-lib=delayimp");
}
