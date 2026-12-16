//! GPUI's HTTP client, for images in chat that point at the web. Each
//! request runs on its own thread with the blocking client the GitHub
//! code already uses; only GETs are supported.

use std::{future::Future, pin::Pin, sync::Arc};

use gpui::http_client::{
    AsyncBody, HttpClient, Request, Response, Url,
    http::{HeaderValue, Method},
};

/// Largest response body we read (25 MB).
const LIMIT: u64 = 25 * 1024 * 1024;

pub struct Client {
    ua: HeaderValue,
}

pub fn client() -> Arc<dyn HttpClient> {
    Arc::new(Client {
        ua: HeaderValue::from_static("sai-rs"),
    })
}

impl HttpClient for Client {
    fn user_agent(&self) -> Option<&HeaderValue> {
        Some(&self.ua)
    }

    fn proxy(&self) -> Option<&Url> {
        None
    }

    fn send(
        &self,
        req: Request<AsyncBody>,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<Response<AsyncBody>>> + Send>> {
        let method = req.method().clone();
        let uri = req.uri().to_string();
        let (tx, rx) = async_channel::bounded(1);
        if method == Method::GET {
            std::thread::spawn(move || {
                let _ = tx.send_blocking(sai_github::fetch(&uri, LIMIT));
            });
        }
        Box::pin(async move {
            if method != Method::GET {
                anyhow::bail!("only GET is supported");
            }
            let f = rx.recv().await??;
            let mut res = Response::builder().status(f.status);
            if let Some(ct) = f.content_type {
                res = res.header("content-type", ct);
            }
            Ok(res.body(AsyncBody::from(f.body))?)
        })
    }
}
