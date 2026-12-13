//! Synchronous API clients. Construct and use inside a blocking worker.
pub mod cloudflare;
pub mod dnspod;

use reqwest::blocking::Client;
use std::time::Duration;
fn http() -> reqwest::Result<Client> {
    Client::builder()
        .timeout(Duration::from_secs(20))
        .redirect(reqwest::redirect::Policy::none())
        .build()
}

#[cfg(test)]
mod tests;
