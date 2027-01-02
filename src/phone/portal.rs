//! Hands the phone the proxy's certificate at `http://10.66.66.1/`.

use http::{header, HeaderValue, Request, Response, StatusCode};
use http_body_util::Full;
use hyper::body::{Bytes, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use std::convert::Infallible;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::timeout;

const TIMEOUT: Duration = Duration::from_secs(30);

pub(super) async fn serve(phone: impl AsyncRead + AsyncWrite + Unpin, certificate: &Bytes) {
    let service =
        service_fn(|request| async move { Ok::<_, Infallible>(answer(&request, certificate)) });
    let connection = http1::Builder::new()
        .keep_alive(false)
        .serve_connection(TokioIo::new(phone), service);
    let _ = timeout(TIMEOUT, connection).await;
}

fn answer(request: &Request<Incoming>, certificate: &Bytes) -> Response<Full<Bytes>> {
    if request.uri().path() != "/" {
        let mut missing = Response::default();
        *missing.status_mut() = StatusCode::NOT_FOUND;
        return missing;
    }
    let mut response = Response::new(Full::new(certificate.clone()));
    let headers = response.headers_mut();
    // With this type, Safari offers to install it.
    let media_type = HeaderValue::from_static("application/x-x509-ca-cert");
    headers.insert(header::CONTENT_TYPE, media_type);
    let name = HeaderValue::from_static("inline; filename=\"akagi-ca.cer\"");
    headers.insert(header::CONTENT_DISPOSITION, name);
    response
}
