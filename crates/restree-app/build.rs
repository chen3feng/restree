fn main() {
    println!("cargo:rerun-if-changed=restree.rc");
    println!("cargo:rerun-if-changed=../../docs/logo/restree.ico");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let version = std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".to_owned());
    let mut numbers = version
        .split('.')
        .map(|part| part.parse::<u32>().unwrap_or(0));
    let numeric = format!(
        "{},{},{},0",
        numbers.next().unwrap_or(0),
        numbers.next().unwrap_or(0),
        numbers.next().unwrap_or(0)
    );

    embed_resource::compile(
        "restree.rc",
        [
            format!("RESTREE_VERSION={numeric}"),
            format!("RESTREE_VERSION_STRING=\"{version}\""),
        ],
    )
    .manifest_optional()
    .expect("failed to compile Windows resources");
}
