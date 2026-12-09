use std::println;

use axum::{Router, response::Html, routing::get};

async fn index() -> Html<&'static str> {
    Html(include_str!("../static/index.html"))
}

#[tokio::main]
async fn main() {
    let host = "127.0.0.1:3000";
    let app = Router::new().route("/", get(index));

    let listener = tokio::net::TcpListener::bind(host).await.unwrap();

    println!("Listening on http://{host}");

    axum::serve(listener, app).await.unwrap();
}
