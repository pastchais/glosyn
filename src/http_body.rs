//! Bounded response bodies shared by translation, audio, and update metadata.

use std::time::Duration;

pub const JSON_LIMIT: usize = 2 * 1024 * 1024;
pub const TEXT_LIMIT: usize = 2 * 1024 * 1024;

#[derive(Debug)]
pub enum BodyError {
    TooLarge(usize),
    Timeout,
    Invalid(String),
}

impl BodyError {
    pub fn is_timeout(&self) -> bool {
        matches!(self, Self::Timeout)
    }
}

impl std::fmt::Display for BodyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLarge(limit) => write!(f, "响应超过 {limit} 字节上限"),
            Self::Timeout => f.write_str("读取响应超时"),
            Self::Invalid(error) => f.write_str(error),
        }
    }
}

pub async fn read_bytes(response: reqwest::Response, limit: usize) -> Result<Vec<u8>, BodyError> {
    read_bytes_with_timeout(response, limit, Duration::from_secs(20)).await
}

async fn read_bytes_with_timeout(
    mut response: reqwest::Response,
    limit: usize,
    timeout: Duration,
) -> Result<Vec<u8>, BodyError> {
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Err(BodyError::TooLarge(limit));
    }
    tokio::time::timeout(timeout, async {
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|error| {
            if error.is_timeout() {
                BodyError::Timeout
            } else {
                BodyError::Invalid(error.without_url().to_string())
            }
        })? {
            if chunk.len() > limit.saturating_sub(bytes.len()) {
                return Err(BodyError::TooLarge(limit));
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    })
    .await
    .map_err(|_| BodyError::Timeout)?
}

pub async fn read_json<T: serde::de::DeserializeOwned>(
    response: reqwest::Response,
) -> Result<T, BodyError> {
    serde_json::from_slice(&read_bytes(response, JSON_LIMIT).await?)
        .map_err(|error| BodyError::Invalid(format!("JSON 格式无效：{error}")))
}

pub async fn read_text(response: reqwest::Response, limit: usize) -> Result<String, BodyError> {
    String::from_utf8(read_bytes(response, limit).await?)
        .map_err(|_| BodyError::Invalid("响应不是有效 UTF-8 文本".into()))
}

pub async fn error_detail(response: reqwest::Response) -> String {
    match read_text(response, 8 * 1024).await {
        Ok(text) => text,
        Err(error) => format!("响应正文读取失败：{error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn receive_headers(stream: &mut tokio::net::TcpStream) {
        let mut header = Vec::new();
        while !header.ends_with(b"\r\n\r\n") {
            assert!(header.len() < 8192);
            header.push(stream.read_u8().await.unwrap());
        }
    }

    #[tokio::test]
    async fn rejects_invalid_utf8_json_and_stalled_bodies() {
        let (reply, server) = response(vec![0xff, 0xfe], 1).await;
        assert!(matches!(
            read_text(reply, 10).await,
            Err(BodyError::Invalid(_))
        ));
        server.await.unwrap();
        let (reply, server) = response(b"{broken".to_vec(), 2).await;
        assert!(read_json::<serde_json::Value>(reply).await.is_err());
        server.await.unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            receive_headers(&mut stream).await;
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\n")
                .await
                .unwrap();
            std::future::pending::<()>().await;
        });
        let reply = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .get(format!("http://{address}"))
            .send()
            .await
            .unwrap();
        let result = read_bytes_with_timeout(reply, 20, Duration::from_millis(20)).await;
        server.abort();
        assert!(matches!(result, Err(BodyError::Timeout)));
    }

    #[tokio::test]
    async fn declared_oversize_and_incomplete_body_are_errors() {
        for (declared, data) in [(100, ""), (4, "x")] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                receive_headers(&mut stream).await;
                stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {declared}\r\nConnection: close\r\n\r\n{data}").as_bytes()).await.unwrap();
            });
            let reply = reqwest::Client::builder()
                .no_proxy()
                .build()
                .unwrap()
                .get(format!("http://{address}"))
                .send()
                .await
                .unwrap();
            let result = read_bytes(reply, 10).await;
            server.await.unwrap();
            if declared > 10 {
                assert!(matches!(result, Err(BodyError::TooLarge(10))));
            } else {
                assert!(matches!(result, Err(BodyError::Invalid(_))));
            }
        }
    }

    async fn response(
        body: Vec<u8>,
        chunk: usize,
    ) -> (reqwest::Response, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            receive_headers(&mut stream).await;
            if stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
                )
                .await
                .is_err()
            {
                return;
            }
            for bytes in body.chunks(chunk) {
                if stream
                    .write_all(format!("{:x}\r\n", bytes.len()).as_bytes())
                    .await
                    .is_err()
                    || stream.write_all(bytes).await.is_err()
                    || stream.write_all(b"\r\n").await.is_err()
                {
                    return;
                }
            }
            let _ = stream.write_all(b"0\r\n\r\n").await;
        });
        let response = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(3))
            .build()
            .unwrap()
            .get(format!("http://{address}"))
            .send()
            .await
            .unwrap();
        (response, server)
    }

    proptest::proptest! {
        #![proptest_config(proptest::test_runner::Config::with_cases(48))]
        #[test]
        fn response_limit_is_independent_of_network_chunking(
            body in proptest::collection::vec(proptest::prelude::any::<u8>(), 0..2048),
            limit in 0usize..2048, chunk in 1usize..256,
        ) {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            let result = runtime.block_on(async {
                let (response, server) = response(body.clone(), chunk).await;
                let result = read_bytes(response, limit).await;
                server.await.unwrap();
                result
            });
            if body.len() <= limit {
                proptest::prop_assert_eq!(result.unwrap(), body);
            } else {
                proptest::prop_assert!(matches!(result, Err(BodyError::TooLarge(_))));
            }
        }
    }
}
