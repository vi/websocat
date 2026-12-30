extern crate hyper;
extern crate websocket;

use self::websocket::stream::r#async::Stream as WsStream;
#[cfg(feature = "ssl")]
use self::websocket::result::WebSocketOtherError;
use self::websocket::{ClientBuilder, WebSocketError};
use futures::future::Future;

use std::net::{SocketAddr, ToSocketAddrs};
use std::rc::Rc;

use self::websocket::client::Url;

use super::{box_up_err, peer_err, BoxedNewPeerFuture, Peer};
#[cfg(feature = "ssl")]
use super::peer_strerr;

#[cfg(feature = "ssl")]
use super::ssl_peer::native_tls;
use super::ws_peer::PeerForWs;
use super::{once, ConstructParams, Options, PeerConstructor, Specifier};

use self::hyper::header::{Authorization, Basic, Headers};
use url::Position;

#[derive(Debug, Clone)]
pub struct WsClient(pub Url);
impl Specifier for WsClient {
    fn construct(&self, p: ConstructParams) -> PeerConstructor {
        let url = self.0.clone();
        once(get_ws_client_peer(&url, p.program_options))
    }
    specifier_boilerplate!(noglobalstate singleconnect no_subspec);
}
specifier_class!(
    name = WsClientClass,
    target = WsClient,
    prefixes = ["ws://"],
    arg_handling = {
        fn construct(self: &WsClientClass, arg: &str) -> super::Result<Rc<dyn Specifier>> {
            Ok(Rc::new(WsClient(format!("ws:{}", arg).parse()?)))
        }
        fn construct_overlay(
            self: &WsClientClass,
            _inner: Rc<dyn Specifier>,
        ) -> super::Result<Rc<dyn Specifier>> {
            panic!("Error: construct_overlay called on non-overlay specifier class")
        }
    },
    overlay = false,
    MessageOriented,
    SingleConnect,
    help = r#"
Insecure (ws://) WebSocket client. Argument is host and URL.

Example: connect to public WebSocket loopback and copy binary chunks from stdin to the websocket.

    websocat - ws://echo.websocket.org/
"#
);

#[cfg(feature = "ssl")]
#[derive(Debug, Clone)]
pub struct WsClientSecure(pub Url);
#[cfg(feature = "ssl")]
impl Specifier for WsClientSecure {
    fn construct(&self, p: ConstructParams) -> PeerConstructor {
        let url = self.0.clone();
        once(get_ws_client_peer(&url, p.program_options))
    }
    specifier_boilerplate!(noglobalstate singleconnect no_subspec);
}
#[cfg(feature = "ssl")]
specifier_class!(
    name = WsClientSecureClass,
    target = WsClientSecure,
    prefixes = ["wss://"],
    arg_handling = {
        fn construct(self: &WsClientSecureClass, arg: &str) -> super::Result<Rc<dyn Specifier>> {
            Ok(Rc::new(WsClient(format!("wss:{}", arg).parse()?)))
        }
        fn construct_overlay(
            self: &WsClientSecureClass,
            _inner: Rc<dyn Specifier>,
        ) -> super::Result<Rc<dyn Specifier>> {
            panic!("Error: construct_overlay called on non-overlay specifier class")
        }
    },
    overlay = false,
    MessageOriented,
    SingleConnect,
    help = r#"
Secure (wss://) WebSocket client. Argument is host and URL.

Example: forward TCP port 4554 to a websocket

    websocat tcp-l:127.0.0.1:4554 wss://127.0.0.1/some_websocket"#
);

#[derive(Debug)]
pub struct WsConnect<T: Specifier>(pub T);
impl<T: Specifier> Specifier for WsConnect<T> {
    fn construct(&self, p: ConstructParams) -> PeerConstructor {
        let inner = self.0.construct(p.clone());

        let url: Url = match p.program_options.ws_c_uri.parse() {
            Ok(x) => x,
            Err(e) => return PeerConstructor::ServeOnce(peer_err(e)),
        };

        let opts = p.program_options;

        inner.map(move |q, _| get_ws_client_peer_wrapped(&url, q, opts.clone()))
    }
    specifier_boilerplate!(noglobalstate has_subspec);
    self_0_is_subspecifier!(proxy_is_multiconnect);
}
specifier_class!(
    name = WsConnectClass,
    target = WsConnect,
    prefixes = ["ws-c:", "c-ws:", "ws-connect:", "connect-ws:"],
    arg_handling = subspec,
    overlay = true,
    MessageOriented,
    MulticonnectnessDependsOnInnerType,
    help = r#"
Low-level WebSocket connector. Argument is a some another address. [A]

URL and Host: header being sent are independent from the underlying connection.

Example: connect to echo server in more explicit way

    websocat --ws-c-uri=ws://echo.websocket.org/ - ws-c:tcp:174.129.224.73:80

Example: connect to echo server, observing WebSocket TCP packet exchange

    websocat --ws-c-uri=ws://echo.websocket.org/ - ws-c:cmd:"socat -v -x - tcp:174.129.224.73:80"

"#
);

/// Perform WebSocket handshake over the already established connection
fn handshake<S>(uri: &Url, opts: Rc<Options>, stream: S) -> BoxedNewPeerFuture
where
    S: WsStream + Send + 'static,
{
    let mut uri = uri.clone();
    let mut h = Headers::new();
    for (hn, hv) in opts.custom_headers.clone() {
        h.append_raw(hn, hv);
    }
    if h.get_raw("Host").is_some() {
        // `ClientBuilder` overwrites `Host` with the host from the URL, unless the URL has none.
        // `file:` is the scheme that allows that. It can't have credentials, so add them here.
        if !uri.username().is_empty() {
            h.set(Authorization(Basic {
                username: uri.username().to_owned(),
                password: uri.password().map(|x| x.to_owned()),
            }));
        }
        let path_and_query = &uri[Position::BeforePath..Position::AfterQuery];
        let path_and_query = path_and_query.strip_prefix('/').unwrap_or(path_and_query);
        uri = match format!("file:///{}", path_and_query).parse() {
            Ok(x) => x,
            Err(e) => return peer_err(e),
        };
    }
    let stage2 = ClientBuilder::from_url(&uri).custom_headers(&h);
    let stage3 = if let Some(ref x) = opts.origin {
        stage2.origin(x.clone())
    } else {
        stage2
    };
    let stage4 = if let Some(ref p) = opts.websocket_protocol {
        stage3.add_protocol(p.to_owned())
    } else {
        stage3
    };
    let stage5 = if let Some(ref v) = opts.websocket_version {
        stage4.version(websocket::header::WebSocketVersion::Unknown(v.clone()))
    } else {
        stage4
    };
    let stage6 = stage5.max_dataframe_size(opts.max_ws_frame_length).max_message_size(opts.max_ws_message_length);
    Box::new(
        stage6
            .async_connect_on(stream)
            .map(move |(duplex, headers)| {
                info!("Connected to ws, response headers: {:?}", headers);
                let close_on_shutdown = !opts.websocket_dont_close;
                super::ws_peer::finish_building_ws_peer(&opts, duplex, close_on_shutdown, None)
            })
            .map_err(box_up_err),
    ) as BoxedNewPeerFuture
}

pub fn get_ws_client_peer(uri: &Url, opts: Rc<Options>) -> BoxedNewPeerFuture {
    info!("get_ws_client_peer");

    let addrs: Vec<SocketAddr> = match uri.to_socket_addrs() {
        Ok(x) => x.collect(),
        Err(e) => return peer_err(WebSocketError::from(e)),
    };
    let tcp = crate::net_peer::tcp_race(&addrs).map_err(WebSocketError::Other);
    let uri = uri.clone();

    #[cfg(feature = "ssl")]
    {
        if uri.scheme() == "wss" || uri.scheme() == "https" {
            let tls = match tls_connector(&opts) {
                Ok(x) => super::ssl_peer::tokio_tls::TlsConnector::from(x),
                Err(_) => return peer_strerr("Failed to make TLS connector"),
            };
            let host = uri.host_str().unwrap_or("").to_owned();
            return Box::new(
                tcp.and_then(move |s| {
                    tls.connect(&host, s)
                        .map_err(|e| WebSocketError::from(WebSocketOtherError::TlsError(e)))
                })
                .map_err(box_up_err)
                .and_then(move |s| handshake(&uri, opts, s)),
            );
        }
    }
    Box::new(
        tcp.map_err(box_up_err)
            .and_then(move |s| handshake(&uri, opts, s)),
    )
}

#[cfg(feature = "ssl")]
fn tls_connector(opts: &Options) -> native_tls::Result<native_tls::TlsConnector> {
    let mut builder = native_tls::TlsConnector::builder();
    builder
        .danger_accept_invalid_certs(opts.tls_insecure)
        .danger_accept_invalid_hostnames(opts.tls_insecure);

    if let Some(ref client_ident) = opts.client_pkcs12_der {
        match native_tls::Identity::from_pkcs12(
            client_ident,
            opts.client_pkcs12_passwd.as_deref().unwrap_or(""),
        ) {
            Ok(identity) => {
                debug!("Adding client identity to the TLS connection");
                builder.identity(identity);
            }
            Err(e) => error!(
                "Unable to parse client identity: {}\nContinuing without a client identity",
                e
            ),
        }
    }
    builder.build()
}

unsafe impl Send for PeerForWs {
    //! https://github.com/cyderize/rust-websocket/issues/168
}

pub fn get_ws_client_peer_wrapped(uri: &Url, inner: Peer, opts: Rc<Options>) -> BoxedNewPeerFuture {
    info!("get_ws_client_peer_wrapped");
    handshake(uri, opts, PeerForWs(inner))
}
