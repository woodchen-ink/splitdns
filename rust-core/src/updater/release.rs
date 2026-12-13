use super::Installer;
use anyhow::{anyhow, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use chrono::{DateTime, Utc};
use ed25519_dalek::{Signature, VerifyingKey};
use reqwest::{Client, Response, StatusCode};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::io::AsyncWriteExt;

pub(super) const LATEST: &str =
    "https://api.github.com/repos/woodchen-ink/splitdns/releases/latest";
const SUMS: &str = "SHA256SUMS";
const SIGNATURE: &str = "SHA256SUMS.sig";
const MAX_SMALL_FILE: usize = 64 << 10;

pub(super) struct Options {
    pub client: Client,
    pub key: VerifyingKey,
    pub download_dir: PathBuf,
    pub installer: Arc<dyn Installer>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Release {
    #[serde(rename(deserialize = "tag_name"))]
    pub tag: String,
    #[serde(
        rename(deserialize = "body"),
        default,
        deserialize_with = "nullable_notes"
    )]
    notes: String,
    #[serde(rename(deserialize = "html_url"))]
    url: String,
    #[serde(rename(serialize = "publishedAt"))]
    published_at: DateTime<Utc>,
    #[serde(skip_serializing, default)]
    assets: Vec<Asset>,
}

fn nullable_notes<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(Option::<String>::deserialize(d)?.unwrap_or_default())
}

#[derive(Clone, Deserialize)]
pub(super) struct Asset {
    name: String,
    #[serde(rename = "browser_download_url")]
    url: String,
    pub size: u64,
}

pub(super) fn version(s: &str) -> Option<[u64; 3]> {
    let s = s.trim();
    let mut parts = s.strip_prefix('v').unwrap_or(s).split('.');
    let mut nums = [0; 3];
    for n in &mut nums {
        let p = parts.next()?;
        if !p.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        *n = p.parse().ok()?;
    }
    parts.next().is_none().then_some(nums)
}

impl Release {
    pub fn newer_than(&self, current: &str) -> bool {
        matches!((version(&self.tag),version(current)), (Some(a), Some(b)) if a > b)
    }

    fn find(&self, name: &str) -> Option<&Asset> {
        self.assets.iter().find(|a| a.name == name)
    }

    pub fn package(&self, opts: &Options) -> Option<&Asset> {
        self.find(SUMS)?;
        self.find(SIGNATURE)?;
        let name = opts.installer.asset_name(&self.tag);
        // Bind the signed filename to this release, not just its architecture.
        if !name.starts_with(&format!("splitdns-{}-", self.tag))
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b))
        {
            return None;
        }
        self.find(&name)
    }
}

pub(super) fn public_key(s: &str) -> Option<VerifyingKey> {
    let raw = STANDARD.decode(s.trim()).ok()?;
    VerifyingKey::from_bytes(&raw.try_into().ok()?).ok()
}

fn verify(key: &VerifyingKey, sums: &[u8], signature: &[u8], name: &str) -> Result<String> {
    let raw = STANDARD
        .decode(std::str::from_utf8(signature)?.trim())
        .context("签名文件格式错误")?;
    key.verify_strict(sums, &Signature::from_slice(&raw)?)
        .context("校验文件签名不匹配, 拒绝安装")?;

    let mut found = None;
    for line in std::str::from_utf8(sums)?.lines() {
        let mut fields = line.split_whitespace();
        let (Some(hash), Some(file), None) = (fields.next(), fields.next(), fields.next()) else {
            continue;
        };
        if file.strip_prefix('*').unwrap_or(file) == name {
            ensure!(found.is_none(), "校验文件里有重复的 {name}");
            ensure!(
                hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
                "安装包摘要格式错误"
            );
            found = Some(hash.to_ascii_lowercase());
        }
    }
    found.ok_or_else(|| anyhow!("校验文件里没有 {name}"))
}

impl Options {
    pub async fn latest(&self, endpoint: &str) -> Result<Release> {
        let mut response = self
            .client
            .get(endpoint)
            .timeout(Duration::from_secs(20))
            .header("Accept", "application/vnd.github+json")
            .send()
            .await
            .context("连不上 GitHub")?;
        if response.status() != StatusCode::OK {
            let body = response.chunk().await?.unwrap_or_default();
            anyhow::bail!(
                "GitHub 返回 HTTP {}: {}",
                response.status().as_u16(),
                String::from_utf8_lossy(&body[..body.len().min(512)])
            );
        }
        response.json().await.context("解析 GitHub 响应失败")
    }

    async fn get(&self, asset: &Asset) -> Result<Response> {
        let response = self
            .client
            .get(&asset.url)
            .send()
            .await
            .context("下载失败")?;
        ensure!(
            response.status() == StatusCode::OK,
            "下载失败: HTTP {}",
            response.status().as_u16()
        );
        Ok(response)
    }

    async fn small_file(&self, rel: &Release, name: &str) -> Result<Vec<u8>> {
        let asset = rel.find(name).ok_or_else(|| anyhow!("缺少 {name}"))?;
        let mut response = self.get(asset).await?;
        let mut bytes = Vec::new();
        while let Some(block) = response.chunk().await? {
            ensure!(
                bytes.len() + block.len() <= MAX_SMALL_FILE,
                "{name} 超出大小限制"
            );
            bytes.extend_from_slice(&block);
        }
        Ok(bytes)
    }

    pub async fn download(
        &self,
        rel: &Release,
        progress: impl Fn(u64, Option<u64>),
    ) -> Result<PathBuf> {
        let asset = rel
            .package(self)
            .ok_or_else(|| anyhow!("没有可自动安装的新版本"))?;
        let sums = self.small_file(rel, SUMS).await?;
        let signature = self.small_file(rel, SIGNATURE).await?;
        let want = verify(&self.key, &sums, &signature, &asset.name)?;

        // Never request or write the executable before verifying its manifest.
        // The private staging directory is dropped on error or cancellation.
        let mut response = self.get(asset).await?;
        let total = response.content_length();
        tokio::fs::create_dir_all(&self.download_dir).await?;
        let stage = tempfile::tempdir_in(&self.download_dir)?;
        let path = stage.path().join(&asset.name);
        let mut file = tokio::fs::File::create_new(&path).await?;
        let mut hash = Sha256::new();
        let mut received = 0;
        while let Some(block) = response.chunk().await.context("下载中断")? {
            file.write_all(&block).await?;
            hash.update(&block);
            received += block.len() as u64;
            progress(received, total);
        }
        file.flush().await?;
        drop(file);
        let got = format!("{:x}", hash.finalize());
        ensure!(
            got == want,
            "安装包摘要与签名清单不符, 拒绝安装 (期望 {want}, 实际 {got})"
        );
        // Installer processes may outlive this app. Shell cleans up on next launch.
        let _ = stage.keep();
        Ok(path)
    }
}
