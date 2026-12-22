use std::{path::Path, process::Command};

fn git(args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(args)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn main() {
    for input in ["src", "Cargo.toml", "Cargo.lock", "build.rs"] {
        println!("cargo:rerun-if-changed={input}");
    }
    // Never use the caller's repository when building an unpacked crate.
    if Path::new(".git").exists() {
        for name in ["HEAD", "index", "packed-refs"]
            .into_iter()
            .chain(git(&["symbolic-ref", "-q", "HEAD"]).as_deref())
        {
            if let Some(path) = git(&["rev-parse", "--git-path", name])
                && Path::new(&path).exists()
            {
                println!("cargo:rerun-if-changed={path}");
            }
        }
        if let Some(sha) = git(&["rev-parse", "--verify", "HEAD"])
            && let Some(status) = git(&[
                "status",
                "--porcelain",
                "--",
                "src",
                "build.rs",
                "Cargo.toml",
                "Cargo.lock",
            ])
        {
            let suffix = if status.is_empty() { "" } else { "-dirty" };
            println!("cargo:rustc-env=TURNCACHE_BUILD={sha}{suffix}");
        }
    }
}
