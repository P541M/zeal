//! Core logic for the `release_tool` example binary.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ring::rand::SystemRandom;
use ring::signature::{Ed25519KeyPair, KeyPair};
use semver::Version;
use sha2::{Digest, Sha256};

use crate::{Artifact, Manifest, ReleaseKey, verify_manifest};

/// Executes a `release_tool` subcommand, writing standard output to `out`.
pub fn run<W: Write>(
    args: &[String],
    signing_key: Option<&str>,
    out: &mut W,
) -> Result<(), String> {
    let Some(cmd) = args.first().map(String::as_str) else {
        return Err(usage().to_string());
    };
    match cmd {
        "keygen" => cmd_keygen(&args[1..], out),
        "manifest" => cmd_manifest(&args[1..], out),
        "sign" => cmd_sign(&args[1..], signing_key, out),
        "verify" => cmd_verify(&args[1..], out),
        _ => Err(usage().to_string()),
    }
}

fn usage() -> &'static str {
    "usage: release_tool <keygen <private-file> | manifest <version> <date> <file>... | sign <manifest> | verify <manifest> <signature> <public-key>>"
}

fn cmd_keygen<W: Write>(args: &[String], out: &mut W) -> Result<(), String> {
    if args.len() != 1 {
        return Err("keygen requires exactly one argument: <private-file>".to_string());
    }
    let path = Path::new(&args[0]);
    let rng = SystemRandom::new();
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng)
        .map_err(|e| format!("failed to generate key pair: {e}"))?;
    let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref())
        .map_err(|e| format!("failed to parse generated key: {e}"))?;

    let private_b64 = STANDARD.encode(pkcs8.as_ref());
    let public_b64 = STANDARD.encode(pair.public_key().as_ref());

    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|e| format!("refusing to overwrite or create {}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
    }
    writeln!(file, "{private_b64}").map_err(|e| format!("failed writing private key: {e}"))?;

    writeln!(out, "{public_b64}").map_err(|e| format!("failed writing output: {e}"))?;
    Ok(())
}

fn cmd_manifest<W: Write>(args: &[String], out: &mut W) -> Result<(), String> {
    if args.len() < 3 {
        return Err("manifest requires <version> <date> <file>...".to_string());
    }
    let version = Version::parse(&args[0])
        .map_err(|e| format!("invalid semver version {:?}: {e}", args[0]))?;
    let published = args[1].clone();

    let mut artifacts = Vec::new();
    for file_arg in &args[2..] {
        let path = Path::new(file_arg);
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| format!("invalid file path: {file_arg}"))?
            .to_string();
        let target = infer_target(&version, &file_name)?;
        let bytes =
            std::fs::read(path).map_err(|e| format!("failed reading {}: {e}", path.display()))?;
        let size = bytes.len() as u64;
        let mut hasher = Sha256::new();
        hasher.update(&bytes);
        let digest = hasher.finalize();
        let mut sha256 = String::with_capacity(64);
        for b in digest {
            sha256.push_str(&format!("{b:02x}"));
        }
        artifacts.push(Artifact {
            target,
            file: file_name,
            size,
            sha256,
        });
    }

    let manifest = Manifest {
        schema: 1,
        version,
        published,
        artifacts,
    };
    let json = serde_json::to_string_pretty(&manifest).map_err(|e| format!("JSON error: {e}"))?;
    writeln!(out, "{json}").map_err(|e| format!("failed writing output: {e}"))?;
    Ok(())
}

fn infer_target(version: &Version, file_name: &str) -> Result<String, String> {
    let prefix = format!("zeal-{version}-");
    let rest = file_name
        .strip_prefix(&prefix)
        .ok_or_else(|| format!("file {file_name:?} does not start with {prefix:?}"))?;
    let target = rest.strip_suffix(".exe").unwrap_or(rest);
    if target.is_empty() {
        return Err(format!("could not infer target from {file_name:?}"));
    }
    Ok(target.to_string())
}

fn cmd_sign<W: Write>(
    args: &[String],
    signing_key: Option<&str>,
    out: &mut W,
) -> Result<(), String> {
    if args.len() != 1 {
        return Err("sign requires exactly one argument: <manifest>".to_string());
    }
    let key_b64 = signing_key
        .ok_or_else(|| "ZEAL_UPDATE_SIGNING_KEY environment variable is not set".to_string())?;
    let pkcs8 = STANDARD
        .decode(key_b64.trim())
        .map_err(|_| "ZEAL_UPDATE_SIGNING_KEY is not valid base64".to_string())?;
    let pair = Ed25519KeyPair::from_pkcs8(&pkcs8)
        .map_err(|_| "ZEAL_UPDATE_SIGNING_KEY is not a valid Ed25519 PKCS#8 key".to_string())?;

    let manifest_bytes =
        std::fs::read(&args[0]).map_err(|e| format!("failed reading {}: {e}", args[0]))?;
    let sig = pair.sign(&manifest_bytes);
    writeln!(out, "{}", STANDARD.encode(sig.as_ref()))
        .map_err(|e| format!("failed writing output: {e}"))?;
    Ok(())
}

fn cmd_verify<W: Write>(args: &[String], out: &mut W) -> Result<(), String> {
    if args.len() != 3 {
        return Err(
            "verify requires three arguments: <manifest> <signature> <public-key>".to_string(),
        );
    }
    let manifest_bytes =
        std::fs::read(&args[0]).map_err(|e| format!("failed reading {}: {e}", args[0]))?;
    let sig_text = read_or_inline(&args[1])?;
    let key_text = read_or_inline(&args[2])?;
    let key = ReleaseKey::from_base64(&key_text).map_err(|e| e.to_string())?;
    verify_manifest(&manifest_bytes, &sig_text, &key).map_err(|e| e.to_string())?;
    writeln!(out, "verified").map_err(|e| format!("failed writing output: {e}"))?;
    Ok(())
}

fn read_or_inline(arg: &str) -> Result<String, String> {
    let path = Path::new(arg);
    if path.is_file() {
        std::fs::read_to_string(path).map_err(|e| format!("failed reading {}: {e}", path.display()))
    } else {
        Ok(arg.to_string())
    }
}
