use std::time::Duration;

#[tokio::main]
async fn main() {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .connect_timeout(Duration::from_secs(10))
        .user_agent("Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/125.0 Safari/537.36")
        .build()
        .unwrap();
    let body = serde_json::json!({"comm":{"ct":24,"cv":0},"topList":{"module":"musicToplist.ToplistInfoServer","method":"GetAll","param":{}}});
    match client
        .post("https://u.y.qq.com/cgi-bin/musicu.fcg")
        .header("Referer", "https://y.qq.com/")
        .header("Origin", "https://y.qq.com")
        .json(&body)
        .send()
        .await
    {
        Ok(resp) => {
            println!("status={}", resp.status());
            let text = resp.text().await.unwrap_or_default();
            println!("len={} head={}", text.len(), &text[..text.len().min(120)]);
        }
        Err(error) => {
            println!("error={error}");
            let mut source = std::error::Error::source(&error);
            while let Some(cause) = source {
                println!("cause={cause}");
                source = cause.source();
            }
        }
    }
}
