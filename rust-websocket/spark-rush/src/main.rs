use std::error::Error;

use axum::{Router, response::Html, routing::get};

async fn index() -> Html<&'static str> {
    Html(include_str!("../templates/index.html"))
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let host = "127.0.0.1:3000";
    let app = Router::new().route("/", get(index));

    let listener = tokio::net::TcpListener::bind(host).await?;

    println!("listening on http://{host}");
    axum::serve(listener, app).await?;
    Ok(())
}
