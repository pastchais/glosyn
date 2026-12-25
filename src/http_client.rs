//! Apply an explicit proxy without changing a caller's HTTP policy.

use std::time::Duration;

const POOL_MAX_IDLE_PER_HOST: usize = 8;
const POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const TCP_KEEPALIVE: Duration = Duration::from_secs(30);

pub(crate) fn build(
    mut builder: reqwest::ClientBuilder,
    proxy_url: Option<&str>,
) -> Result<reqwest::Client, reqwest::Error> {
    builder = builder
        .pool_max_idle_per_host(POOL_MAX_IDLE_PER_HOST)
        .pool_idle_timeout(POOL_IDLE_TIMEOUT)
        .tcp_keepalive(TCP_KEEPALIVE);
    if let Some(url) = proxy_url {
        builder = builder.proxy(reqwest::Proxy::all(url)?);
    }
    builder.build()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn read_headers(stream: &mut tokio::net::TcpStream) -> String {
        tokio::time::timeout(Duration::from_secs(3), async {
            let mut bytes = Vec::new();
            while !bytes.ends_with(b"\r\n\r\n") {
                assert!(bytes.len() < 8192, "request headers exceeded fixture limit");
                bytes.push(stream.read_u8().await.unwrap());
            }
            String::from_utf8(bytes).unwrap()
        })
        .await
        .unwrap()
    }

    proptest::proptest! {
        #![proptest_config(proptest::test_runner::Config::with_cases(32))]

        #[test]
        fn malformed_explicit_proxy_is_an_error_not_a_direct_connection(port in 1u16..=u16::MAX) {
            let invalid = format!("http://[invalid:{port}");
            proptest::prop_assert!(build(reqwest::Client::builder().no_proxy(), Some(&invalid)).is_err());
        }

        #[test]
        fn explicit_proxy_keeps_headers_cookies_and_redirect_policy(token in "[a-z]{1,24}") {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            runtime.block_on(async {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let proxy = format!("http://{}", listener.local_addr().unwrap());
                let cookie = token.clone();
                let server = tokio::spawn(async move {
                    let mut requests = Vec::new();
                    for index in 0..2 {
                        let (mut stream, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept()).await.unwrap().unwrap();
                        requests.push(read_headers(&mut stream).await);
                        let response = if index == 0 {
                            format!("HTTP/1.1 302 Found\r\nLocation: http://proxy-fixture.invalid/redirected\r\nSet-Cookie: session={cookie}; Path=/\r\n")
                        } else {
                            "HTTP/1.1 200 OK\r\n".to_owned()
                        };
                        stream.write_all(format!("{response}Content-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
                    }
                    requests
                });
                let client = build(reqwest::Client::builder().no_proxy()
                    .timeout(Duration::from_secs(2)).user_agent(&token)
                    .cookie_store(true).redirect(reqwest::redirect::Policy::none()), Some(&proxy)).unwrap();
                let first = client.get("http://proxy-fixture.invalid/start").send().await.unwrap();
                assert_eq!(first.status(), reqwest::StatusCode::FOUND);
                let next = client.get("http://proxy-fixture.invalid/next").send().await.unwrap();
                assert_eq!(next.status(), reqwest::StatusCode::OK);
                let requests = server.await.unwrap();
                assert!(requests[0].starts_with("GET http://proxy-fixture.invalid/start HTTP/1.1\r\n"));
                assert!(requests[1].starts_with("GET http://proxy-fixture.invalid/next HTTP/1.1\r\n"));
                for request in &requests {
                    assert!(request.to_ascii_lowercase().contains(&format!("\r\nuser-agent: {token}\r\n")));
                }
                assert!(requests[1].contains(&format!("session={token}")));
            });
        }
    }

    #[tokio::test]
    async fn no_explicit_proxy_preserves_timeouts_and_https_only() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let https = build(reqwest::Client::builder().no_proxy().https_only(true), None).unwrap();
        assert!(https.get(&url).send().await.unwrap_err().is_builder());

        let (release, wait) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (mut stream, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept())
                .await
                .unwrap()
                .unwrap();
            read_headers(&mut stream).await;
            let _ = wait.await;
        });
        let client = build(
            reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(2))
                .read_timeout(Duration::from_millis(80)),
            None,
        )
        .unwrap();
        assert!(client.get(url).send().await.unwrap_err().is_timeout());
        release.send(()).unwrap();
        server.await.unwrap();
    }
}
