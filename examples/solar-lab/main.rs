mod model;

use model::Lab;
use std::{error::Error as StdError, io::Read};
use tiny_http::{Header, Method, Request, Response, Server, StatusCode};

const MAX_REQUEST_BYTES: u64 = 4096;

fn main() -> Result<(), Box<dyn StdError + Send + Sync>> {
    let lab = Lab::new()?;
    let port =
        std::env::var("GRAPHWRIGHT_DEMO_PORT").map_or(Ok(8080), |value| value.parse::<u16>())?;
    let server = Server::http(("127.0.0.1", port))?;
    println!(
        "Graphwright Solar Lab is listening at http://{}",
        server.server_addr()
    );

    for mut request in server.incoming_requests() {
        let response = route(&mut request, &lab);
        if let Err(error) = request.respond(response) {
            eprintln!("Could not send the response: {error}");
        }
    }
    Ok(())
}

type Reply = Response<std::io::Cursor<Vec<u8>>>;

fn route(request: &mut Request, lab: &Lab) -> Reply {
    let path = request.url().split('?').next().unwrap_or("/");
    match (request.method(), path) {
        (&Method::Get, "/") => reply(
            200,
            "text/html; charset=utf-8",
            include_bytes!("index.html").to_vec(),
        ),
        (&Method::Get, "/styles.css") => reply(
            200,
            "text/css; charset=utf-8",
            include_bytes!("styles.css").to_vec(),
        ),
        (&Method::Get, "/app.js") => reply(
            200,
            "text/javascript; charset=utf-8",
            include_bytes!("app.js").to_vec(),
        ),
        (&Method::Get, "/api/run") => run(lab, None),
        (&Method::Post, "/api/run") => {
            let json = request.headers().iter().any(|header| {
                header.field.equiv("Content-Type")
                    && header
                        .value
                        .as_str()
                        .split(';')
                        .next()
                        .is_some_and(|value| value.trim().eq_ignore_ascii_case("application/json"))
            });
            if !json {
                return problem(415, "Send the scenario as application/json.");
            }
            if request
                .body_length()
                .is_some_and(|size| size as u64 > MAX_REQUEST_BYTES)
            {
                return problem(413, "The scenario is too large.");
            }
            let mut body = Vec::new();
            if request
                .as_reader()
                .take(MAX_REQUEST_BYTES + 1)
                .read_to_end(&mut body)
                .is_err()
            {
                return problem(400, "Could not read the scenario.");
            }
            if body.len() as u64 > MAX_REQUEST_BYTES {
                return problem(413, "The scenario is too large.");
            }
            match serde_json::from_slice(&body) {
                Ok(values) => run(lab, Some(values)),
                Err(_) => problem(
                    400,
                    "Provide one number for each of the five scenario parameters.",
                ),
            }
        }
        (_, "/api/run") => problem(405, "Use GET or POST to run a scenario.")
            .with_header(Header::from_bytes("Allow", "GET, POST").unwrap()),
        _ => problem(404, "This page could not be found."),
    }
}

fn run(lab: &Lab, params: Option<model::Assumptions>) -> Reply {
    match lab.run(params) {
        Ok(body) => reply(200, "application/json", body),
        Err(error) => {
            eprintln!("The lab could not run the model: {error}");
            problem(500, "Graphwright could not run the model.")
        }
    }
}

fn problem(status: u16, message: &str) -> Reply {
    reply(
        status,
        "application/json",
        serde_json::json!({ "error": message })
            .to_string()
            .into_bytes(),
    )
}

fn reply(status: u16, content_type: &str, body: Vec<u8>) -> Reply {
    Response::from_data(body)
        .with_status_code(StatusCode(status))
        .with_header(Header::from_bytes("Content-Type", content_type).unwrap())
        .with_header(Header::from_bytes("Cache-Control", "no-store").unwrap())
}
