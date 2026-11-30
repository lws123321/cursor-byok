use super::{model_input, setup, MODELS_PATH};
use futures_util::future::try_join_all;
use serde_json::{json, Value};
use std::time::Instant;

/// Local API timing only: a real loopback listener and SQLite, no WebView or upstream provider.
#[tokio::test]
#[ignore = "run explicitly to compare desktop save and refresh paths"]
async fn compare_model_save_refresh() {
    let (router, _, _store, _dir) = setup().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let full = [
        "models",
        "llm-calls?limit=200",
        "overview",
        "settings/observability",
        "settings/ports",
        "settings/pricing",
        "harness/cursor/status",
        "plugins/runtime",
        "plugins",
    ];
    let mut samples = [Vec::new(), Vec::new()];
    for round in 0..25 {
        for pass in 0..2 {
            let scope = (round + pass) % 2;
            let input = model_input();
            let models: Vec<_> = (0..3)
                .map(|i| {
                    let mut m = input.clone();
                    m.model_id = format!("bench-{i}");
                    m
                })
                .collect();
            let payload = json!({"models": models});
            let start = Instant::now();
            let saved: Vec<Value> = client
                .post(format!("{origin}{MODELS_PATH}"))
                .json(&payload)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json()
                .await
                .unwrap();
            let paths = if scope == 0 { &full[..] } else { &full[..1] };
            try_join_all(paths.iter().map(|path| {
                let request = client.get(format!("{origin}/__byok-api__/api/{path}"));
                async {
                    request
                        .send()
                        .await?
                        .error_for_status()?
                        .json::<Value>()
                        .await
                }
            }))
            .await
            .unwrap();
            if round >= 5 {
                samples[scope].push(start.elapsed().as_secs_f64() * 1000.0);
            }
            assert_eq!(saved.len(), 3);
            for row in saved {
                client
                    .delete(format!(
                        "{origin}{MODELS_PATH}/{}",
                        row["model_hash"].as_str().unwrap()
                    ))
                    .send()
                    .await
                    .unwrap()
                    .error_for_status()
                    .unwrap();
            }
        }
    }
    for (name, mut times) in ["full", "models"].into_iter().zip(samples) {
        times.sort_by(f64::total_cmp);
        println!(
            "model-save {name}: n={} p50={:.2}ms p95={:.2}ms",
            times.len(),
            (times[9] + times[10]) / 2.0,
            times[18]
        );
    }
    server.abort();
}
