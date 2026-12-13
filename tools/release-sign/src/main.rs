use anyhow::{bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use rand_core::OsRng;
use sha2::{Digest, Sha256};
use std::{
    env,
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};

const SUMS: &str = "SHA256SUMS";
const SIG: &str = "SHA256SUMS.sig";

fn main() -> Result<()> {
    let (mut keygen, mut dir, mut pub_path) = (false, None, None);
    let mut args = env::args_os().skip(1);
    while let Some(flag) = args.next() {
        match flag.to_str() {
            Some("-keygen" | "--keygen") if !keygen => keygen = true,
            Some("-dir" | "--dir") if dir.is_none() => {
                dir = Some(PathBuf::from(args.next().context("缺少 -dir 参数值")?))
            }
            Some("-pub" | "--pub") if pub_path.is_none() => {
                pub_path = Some(PathBuf::from(args.next().context("缺少 -pub 参数值")?))
            }
            _ => bail!("用法: splitdns-release-sign (-keygen | -dir <目录>) -pub <公钥>"),
        }
    }
    let pub_path = pub_path.context("必须指定 -pub")?;
    if keygen {
        ensure!(dir.is_none(), "-keygen 与 -dir 不能同时指定");
        let private = SigningKey::generate(&mut OsRng);
        fs::write(
            &pub_path,
            format!("{}\n", STANDARD.encode(private.verifying_key().as_bytes())),
        )?;
        // 与原工具保持一致：仅在明确请求生成时把 seed 送到 stdout，供调用方直接传入密钥库。
        print!("{}", STANDARD.encode(private.to_bytes()));
        eprintln!("公钥已写入 {}", pub_path.display());
    } else {
        let dir = dir.context("必须指定 -dir 或 -keygen")?;
        let private = SigningKey::from_bytes(&decode_key(
            &env::var("UPDATE_SIGNING_KEY").context("缺少 UPDATE_SIGNING_KEY")?,
            "私钥",
        )?);
        let public =
            VerifyingKey::from_bytes(&decode_key(&fs::read_to_string(pub_path)?, "公钥")?)?;
        let count = sign_directory(&dir, &private, &public)?;
        println!("已签名 {count} 个发布文件");
    }
    Ok(())
}

fn decode_key(text: &str, description: &str) -> Result<[u8; 32]> {
    STANDARD
        .decode(text.trim())
        .with_context(|| format!("{description}不是合法的 base64"))?
        .try_into()
        .map_err(|_| anyhow::anyhow!("{description}不是 32 字节"))
}

fn sign_directory(dir: &Path, private: &SigningKey, public: &VerifyingKey) -> Result<usize> {
    ensure!(
        private.verifying_key() == *public,
        "签名密钥与发布公钥不是一对"
    );
    let mut lines = vec![];
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_str().context("产物名称不是 UTF-8")?;
        if name == SUMS || name == SIG || entry.file_type()?.is_dir() {
            continue;
        }
        ensure!(entry.file_type()?.is_file(), "拒绝签名非普通文件: {name}");
        // 老客户端以空白切分格式，空白文件名无法被更新器正确识别。
        ensure!(
            !name.chars().any(char::is_whitespace) && !name.starts_with('*'),
            "产物文件名与更新清单格式不兼容: {name}"
        );
        let mut hash = Sha256::new();
        io::copy(&mut File::open(entry.path())?, &mut hash)?;
        lines.push(format!("{:x}  {name}", hash.finalize()));
    }
    ensure!(!lines.is_empty(), "没有可签名的发布文件");
    lines.sort_unstable();
    let manifest = format!("{}\n", lines.join("\n"));
    let signature: Signature = private.sign(manifest.as_bytes());
    public.verify_strict(manifest.as_bytes(), &signature)?;
    fs::write(dir.join(SUMS), &manifest)?;
    fs::write(
        dir.join(SIG),
        format!("{}\n", STANDARD.encode(signature.to_bytes())),
    )?;
    Ok(lines.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signs_exact_legacy_manifest_and_rejects_wrong_key() -> Result<()> {
        let root = env::temp_dir().join(format!("splitdns-sign-{}", std::process::id()));
        fs::create_dir(&root)?;
        let result = (|| -> Result<()> {
            let signer = SigningKey::from_bytes(&[7; 32]);
            let wrong = SigningKey::from_bytes(&[8; 32]).verifying_key();
            fs::write(root.join("package.zip"), b"abc")?;
            assert!(sign_directory(&root, &signer, &wrong).is_err());
            assert!(!root.join(SUMS).exists());
            assert_eq!(sign_directory(&root, &signer, &signer.verifying_key())?, 1);
            let bytes = fs::read(root.join(SUMS))?;
            assert_eq!(
                bytes,
                b"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  package.zip\n"
            );
            let sig = fs::read_to_string(root.join(SIG))?;
            let decoded = Signature::try_from(STANDARD.decode(sig.trim())?.as_slice())?;
            signer.verifying_key().verify_strict(&bytes, &decoded)?;
            Ok(())
        })();
        fs::remove_dir_all(root)?;
        result
    }
}
