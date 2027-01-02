use std::net::{IpAddr, SocketAddr};

use http::{uri::Authority, Uri};
use tracing::{debug, warn};

use crate::cli::WebsocatArgs;

use super::{
    types::{
        Endpoint, EndpointDiscriminants, Overlay, OverlayDiscriminants, PreparatoryAction,
        SocketType, SpecifierStack, WebsocatInvocation, WebsocatInvocationStacks,
    },
    utils::IdentifierGenerator,
};

impl WebsocatInvocation {
    pub fn patches(&mut self, vars: &mut IdentifierGenerator) -> anyhow::Result<()> {
        self.stacks
            .apply_to_all(|x| x.maybe_patch_existing_ws_request(&self.opts))?;
        self.stacks
            .apply_to_all(|x| x.maybe_splitup_client_ws_endpoint())?;
        self.stacks
            .apply_to_all(|x| x.maybe_splitup_ws_c_overlay(&self.opts))?;
        self.stacks
            .apply_to_all(|x| x.maybe_splitup_ws_u_overlay(&self.opts))?;
        self.stacks
            .apply_to_all(|x| x.maybe_splitup_server_ws_endpoint())?;
        if (self.opts.ping_interval.is_some() || self.opts.ping_interval_us.is_some())
            && !self.stacks.uses_overlay(OverlayDiscriminants::Pinger)
        {
            self.stacks
                .apply_to_all(|x| x.insert_pinger_after_ws_framer())?;
        }
        if !self.opts.late_resolve {
            self.stacks
                .apply_to_all(|x| x.maybe_early_resolve(&mut self.beginning, vars))?;
        }
        self.maybe_fill_in_tls_details(vars)?;

        if self.opts.log_traffic
            && !self.stacks.right.insert_log_overlay()
            && !self.stacks.left.insert_log_overlay()
        {
            warn!("Failed to automaticelly insert log: overlay");
        }
        self.stacks.apply_to_all(|x| x.fill_in_log_overlay_type())?;

        if !self.opts.less_fixups {
            self.maybe_auto_insert_write_splitoff_overlay()?;
        }

        let mut write_splitoff = std::mem::take(&mut self.stacks.write_splitoff);
        self.stacks
            .apply_to_all(|x| x.maybe_process_writesplitoff(&mut write_splitoff, &self.opts))?;

        let session_typ_so_far = self.session_socket_type();
        self.stacks
            .apply_to_all(|x| x.infer_mirror_type(session_typ_so_far))?;

        if !self.opts.less_fixups {
            self.check_tee_overlay_count()?;
        }
        if !self.opts.less_fixups {
            self.maybe_auto_insert_tee()?;
        }

        let mut tee = std::mem::take(&mut self.stacks.tee);
        self.stacks
            .apply_to_all(|x| x.maybe_process_tee(&mut tee, &self.opts))?;

        self.maybe_insert_chunker()?;

        if !self.opts.less_fixups {
            self.maybe_insert_reuser();
        }

        self.stacks
            .apply_to_all(|x| x.check_required_socket_types(&self.opts))?;

        self.stacks
            .apply_to_all(|x| x.maybe_process_reuser(vars, &mut self.beginning))?;

        Ok(())
    }
}
impl WebsocatInvocationStacks {
    fn apply_to_all(
        &mut self,
        mut f: impl FnMut(&mut SpecifierStack) -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        f(&mut self.left)?;
        f(&mut self.right)?;
        if let Some(ref mut splt) = self.write_splitoff {
            f(splt)?;
        }
        for flt in &mut self.filter {
            f(flt)?;
        }
        for flt in &mut self.filter_reverse {
            f(flt)?;
        }
        for flt in &mut self.tee {
            f(flt)?;
        }
        Ok(())
    }

    fn check_if_any_stack(&self, f: impl Fn(&SpecifierStack) -> bool + Copy) -> bool {
        f(&self.left)
            || f(&self.right)
            || self.write_splitoff.iter().any(f)
            || self.filter.iter().any(f)
            || self.filter_reverse.iter().any(f)
            || self.tee.iter().any(f)
    }

    /// Check for an overlay anywhere in the invocation, including in `--tee`, `--filter` or `--write-splitoff`
    pub(super) fn uses_overlay(&self, x: OverlayDiscriminants) -> bool {
        self.check_if_any_stack(|s| s.contains_overlay_nested(x))
    }
}
impl WebsocatInvocation {
    fn maybe_auto_insert_write_splitoff_overlay(&mut self) -> anyhow::Result<()> {
        if self.opts.write_splitoff.is_some()
            && !self
                .stacks
                .check_if_any_stack(|s| s.contains_overlay(OverlayDiscriminants::WriteSplitoff))
        {
            debug!("Auto-inserting write-splitoff: overlay");
            self.stacks.right.overlays.push(Overlay::WriteSplitoff);
        }
        Ok(())
    }

    fn check_tee_overlay_count(&mut self) -> anyhow::Result<()> {
        let mut count = 0usize;
        self.stacks.apply_to_all(|x| {
            for ovl in &x.overlays {
                if matches!(ovl, Overlay::Tee { .. }) {
                    count += 1;
                }
            }
            Ok(())
        })?;
        if count > 1 {
            anyhow::bail!("Too many tee: overlays specified in the stack. Only one is supported");
        }
        if self
            .stacks
            .tee
            .iter()
            .any(|x| x.contains_overlay(OverlayDiscriminants::Tee))
        {
            anyhow::bail!("--tee specifier cannot itself contain `tee:` overlays");
        }
        Ok(())
    }

    fn maybe_auto_insert_tee(&mut self) -> anyhow::Result<()> {
        let mut count = 0usize;
        self.stacks.apply_to_all(|x| {
            for ovl in &x.overlays {
                if matches!(ovl, Overlay::Tee { .. }) {
                    count += 1;
                }
            }
            Ok(())
        })?;
        if count == 0 && !self.opts.tee.is_empty() {
            debug!("Auto-inserting tee: overlay");
            self.stacks.right.overlays.push(Overlay::Tee);
        }
        Ok(())
    }

    fn maybe_insert_chunker(&mut self) -> anyhow::Result<()> {
        if self.opts.exec_dup2.is_some() {
            // dup2 mode is speial, it ignores any overlays and directly forwards
            // file desciptor to process. messages vs bytestreams distinction does not matter in this mode.
            return Ok(());
        }

        // use Datagrams copying type (and auto-insert appropriate overlays) if at least one of things expects datagrams.

        let right_typ = self.stacks.right.provides_socket_type();
        let left_typ = self.stacks.left.provides_socket_type();

        if right_typ == SocketType::SocketSender {
            // this type is special; right side will omit SpecifierStack scenario printer completely
            return Ok(());
        }

        let mut working_copying_type = left_typ;
        if right_typ.is_dgrms() {
            working_copying_type = SocketType::Datarams;
        }

        for x in &self.stacks.filter {
            if x.provides_socket_type().is_dgrms() {
                working_copying_type = SocketType::Datarams;
            }
        }
        for x in &self.stacks.filter_reverse {
            if x.provides_socket_type().is_dgrms() {
                working_copying_type = SocketType::Datarams;
            }
        }

        if working_copying_type.is_bstrm() {
            // everything is already ByteStream
            return Ok(());
        }

        let overlay_to_insert = || {
            if self.opts.binary {
                Overlay::StreamChunks
            } else {
                Overlay::LineChunks
            }
        };

        if left_typ.is_bstrm() {
            self.stacks.left.overlays.push(overlay_to_insert());
        }
        if right_typ.is_bstrm() {
            self.stacks.right.overlays.push(overlay_to_insert());
        }

        for x in &mut self.stacks.filter {
            if x.provides_socket_type().is_bstrm() {
                x.overlays.push(overlay_to_insert());
            }
        }
        for x in &mut self.stacks.filter_reverse {
            if x.provides_socket_type().is_bstrm() {
                x.overlays.push(overlay_to_insert());
            }
        }

        let final_left_type = self.stacks.left.provides_socket_type();
        let final_right_type = self.stacks.right.provides_socket_type();
        if final_left_type != final_right_type {
            anyhow::bail!("Socket type mismatch; at the left: {final_left_type:?}, at the right: {final_right_type:?}");
        }
        Ok(())
    }

    fn maybe_insert_reuser(&mut self) {
        if self.session_socket_type() == SocketType::Datarams
            && self.stacks.left.is_multiconn(&self.opts)
            && self.stacks.right.prefers_being_single(&self.opts)
        {
            self.stacks.right.overlays.push(Overlay::SimpleReuser);
        }
    }

    fn maybe_fill_in_tls_details(&mut self, vars: &mut IdentifierGenerator) -> anyhow::Result<()> {
        if let Some(ref d) = self.opts.tls_domain {
            let mut patch_occurred = false;
            for x in self
                .stacks
                .left
                .overlays
                .iter_mut()
                .chain(self.stacks.right.overlays.iter_mut())
            {
                if let Overlay::TlsClient { domain, .. } = x {
                    if domain != d {
                        *domain = d.clone();
                        patch_occurred = true;
                    }
                }
            }
            if !patch_occurred {
                warn!("--tls-domain option did not affect anything");
            }
        }

        let mut need_to_insert_context = false;
        for x in self
            .stacks
            .left
            .overlays
            .iter()
            .chain(self.stacks.right.overlays.iter())
        {
            match x {
                Overlay::TlsClient {
                    varname_for_connector,
                    ..
                } if varname_for_connector.is_empty() => need_to_insert_context = true,
                _ => (),
            }
        }
        if !need_to_insert_context {
            return Ok(());
        }
        let varname_for_connector = vars.getnewvarname("tlsctx");
        let v = varname_for_connector.clone();
        self.beginning.push(PreparatoryAction::CreateTlsConnector {
            varname_for_connector,
        });
        for x in self
            .stacks
            .left
            .overlays
            .iter_mut()
            .chain(self.stacks.right.overlays.iter_mut())
        {
            match x {
                Overlay::TlsClient {
                    varname_for_connector,
                    ..
                } if varname_for_connector.is_empty() => {
                    *varname_for_connector = v.clone();
                }
                _ => (),
            }
        }
        Ok(())
    }
}

struct MyUrlParts {
    auth: Option<Authority>,
    /// just the path part
    newurl: Uri,
}

impl MyUrlParts {
    fn process_url(u: &Uri) -> anyhow::Result<Self> {
        let mut parts = u.clone().into_parts();

        let auth = parts.authority.take();
        if let Some(ref auth) = auth {
            if auth.as_str().contains('@') {
                anyhow::bail!("Usernames in URLs not supported");
            }
        }

        parts.scheme = None;
        let mut newurl = Uri::from_parts(parts).unwrap();

        if newurl.path().is_empty() {
            debug!("Patching empty URL to be /");
            newurl = Uri::from_static("/");
        }
        Ok(MyUrlParts { auth, newurl })
    }
}

impl SpecifierStack {
    fn maybe_splitup_client_ws_endpoint(&mut self) -> anyhow::Result<()> {
        match self.innermost {
            Endpoint::WsUrl(ref u) | Endpoint::WssUrl(ref u) => {
                let MyUrlParts { auth, newurl } = MyUrlParts::process_url(u)?;

                // URI should be checked to be a full one in `fromstr.rs`.
                let auth = auth.unwrap();

                let wss_mode = match self.innermost {
                    Endpoint::WsUrl(_) => false,
                    Endpoint::WssUrl(_) => true,
                    _ => unreachable!(),
                };

                let default_port = if wss_mode { 443 } else { 80 };
                let mut host = auth.host();
                // Not `auth.port_u16()`: it returns `None` for an invalid port like `99999` too.
                let port = match auth.as_str()[host.len()..].strip_prefix(':') {
                    None | Some("") => default_port,
                    Some(p) => match p.parse() {
                        Ok(p) => p,
                        Err(_) => anyhow::bail!("Invalid port in URL: {p}"),
                    },
                };

                if host.starts_with('[') && host.ends_with(']') {
                    host = host.strip_prefix('[').unwrap().strip_suffix(']').unwrap();
                }

                let ip: Result<IpAddr, _> = host.parse();

                match ip {
                    Ok(ip) => {
                        let addr = SocketAddr::new(ip, port);

                        self.innermost = Endpoint::TcpConnectByIp(addr);
                    }
                    Err(_) => {
                        self.innermost = Endpoint::TcpConnectByLateHostname {
                            hostname: format!("{host}:{port}"),
                        };
                    }
                };

                self.overlays.insert(
                    0,
                    Overlay::WsUpgrade {
                        uri: newurl,
                        host: Some(auth.to_string()),
                    },
                );
                self.overlays
                    .insert(1, Overlay::WsFramer { client_mode: true });

                if wss_mode {
                    self.overlays.insert(
                        0,
                        Overlay::TlsClient {
                            domain: host.to_owned(),
                            varname_for_connector: String::new(),
                        },
                    );
                }
            }
            _ => (),
        }
        Ok(())
    }

    fn maybe_patch_existing_ws_request(&mut self, opts: &WebsocatArgs) -> anyhow::Result<()> {
        for ovl in &mut self.overlays {
            if let Overlay::WsUpgrade { uri, host } = ovl {
                if let Some(ref ws_c_uri) = opts.ws_c_uri {
                    if uri == "/" && host.is_none() {
                        let ws_c_uri = Uri::try_from(ws_c_uri)?;
                        let MyUrlParts { auth, newurl } = MyUrlParts::process_url(&ws_c_uri)?;
                        *uri = newurl;
                        *host = auth.map(|x| x.to_string());
                    }
                }
            }
        }
        Ok(())
    }

    fn maybe_splitup_ws_c_overlay(&mut self, opts: &WebsocatArgs) -> anyhow::Result<()> {
        let Some((position_to_redact, _)) = self
            .overlays
            .iter()
            .enumerate()
            .find(|(_, ovl)| matches!(ovl, Overlay::WsClient))
        else {
            return Ok(());
        };

        let uri = Uri::try_from(opts.ws_c_uri.as_deref().unwrap_or("/"))?;
        let MyUrlParts { auth, newurl } = MyUrlParts::process_url(&uri)?;

        self.overlays.remove(position_to_redact);
        self.overlays.insert(
            position_to_redact,
            Overlay::WsUpgrade {
                uri: newurl,
                host: auth.map(|x| x.to_string()),
            },
        );
        self.overlays.insert(
            position_to_redact + 1,
            Overlay::WsFramer { client_mode: true },
        );

        Ok(())
    }

    fn maybe_splitup_ws_u_overlay(&mut self, _opts: &WebsocatArgs) -> anyhow::Result<()> {
        let Some((position_to_redact, _)) = self
            .overlays
            .iter()
            .enumerate()
            .find(|(_, ovl)| matches!(ovl, Overlay::WsServer))
        else {
            return Ok(());
        };

        self.overlays.remove(position_to_redact);
        self.overlays
            .insert(position_to_redact, Overlay::WsAccept {});
        self.overlays.insert(
            position_to_redact + 1,
            Overlay::WsFramer { client_mode: false },
        );

        Ok(())
    }

    fn maybe_splitup_server_ws_endpoint(&mut self) -> anyhow::Result<()> {
        if let Endpoint::WsListen(a) = self.innermost {
            self.innermost = Endpoint::TcpListen(a);

            self.overlays.insert(0, Overlay::WsAccept {});
            self.overlays
                .insert(1, Overlay::WsFramer { client_mode: false });
        }
        Ok(())
    }

    fn insert_pinger_after_ws_framer(&mut self) -> anyhow::Result<()> {
        let Some(i) = self
            .overlays
            .iter()
            .position(|ovl| matches!(ovl, Overlay::WsFramer { .. }))
        else {
            return Ok(());
        };
        self.overlays.insert(i + 1, Overlay::Pinger);
        Ok(())
    }

    fn maybe_early_resolve(
        &mut self,
        beginning: &mut Vec<PreparatoryAction>,
        vars: &mut IdentifierGenerator,
    ) -> anyhow::Result<()> {
        if let Endpoint::TcpConnectByLateHostname { hostname } = &self.innermost {
            let varname_for_addrs = vars.getnewvarname("addrs");
            beginning.push(PreparatoryAction::ResolveHostname {
                hostname: hostname.clone(),
                varname_for_addrs: varname_for_addrs.clone(),
            });
            self.innermost = Endpoint::TcpConnectByEarlyHostname { varname_for_addrs };
        }
        Ok(())
    }

    fn fill_in_log_overlay_type(&mut self) -> anyhow::Result<()> {
        let mut typ = self.innermost.provides_socket_type();
        for ovl in &mut self.overlays {
            match ovl {
                Overlay::Log { datagram_mode } => {
                    *datagram_mode = typ == SocketType::Datarams;
                }
                x => {
                    if let Some(nct) = x.provides_socket_type() {
                        typ = nct
                    }
                }
            }
        }
        Ok(())
    }
    fn infer_mirror_type(&mut self, outer_socket_type: SocketType) -> anyhow::Result<()> {
        let mut resulting_type = outer_socket_type;
        for ovl in self.overlays.iter().rev() {
            if let Some(t) = ovl.requires_socket_type() {
                resulting_type = t;
            }
        }
        if let Endpoint::Mirror { datagram_mode } = &mut self.innermost {
            if resulting_type.is_dgrms() {
                *datagram_mode = true;
            }
        }
        Ok(())
    }

    /// returns true if it was inserted (or `log:` already present)
    fn insert_log_overlay(&mut self) -> bool {
        let mut index = None;
        for (i, ovl) in self.overlays.iter().enumerate() {
            match ovl {
                Overlay::WsUpgrade { .. } => (),
                Overlay::WsAccept { .. } => (),
                Overlay::WsFramer { .. } => (),
                Overlay::TlsClient { .. } => {
                    index = Some(i);
                    break;
                }
                Overlay::StreamChunks => (),
                Overlay::Log { .. } => return true,
                Overlay::LineChunks => (),
                Overlay::WsClient => (),
                Overlay::WsServer => (),
                Overlay::ReadChunkLimiter => (),
                Overlay::WriteChunkLimiter => (),
                Overlay::WriteBuffer => (),
                Overlay::LengthPrefixedChunks => (),
                Overlay::SimpleReuser => (),
                Overlay::WriteSplitoff => (),
                Overlay::Defragment => (),
                Overlay::Tee => (),
                Overlay::Pinger => (),
            }
        }
        if let Some(i) = index {
            self.overlays.insert(
                i + 1,
                Overlay::Log {
                    datagram_mode: false,
                },
            );
            true
        } else {
            let do_insert = match &self.innermost {
                Endpoint::TcpConnectByEarlyHostname { .. } => true,
                Endpoint::TcpConnectByLateHostname { .. } => true,
                Endpoint::TcpConnectByIp(_) => true,
                Endpoint::TcpListen(_) => true,
                Endpoint::TcpListenFd(_) => true,
                Endpoint::TcpListenFdNamed(_) => true,
                Endpoint::WsUrl(_) => false,
                Endpoint::WssUrl(_) => false,
                Endpoint::WsListen(_) => false,
                Endpoint::Stdio => false,
                Endpoint::UdpConnect(_) => true,
                Endpoint::UdpBind(_) => true,
                Endpoint::UdpFd(_) => true,
                Endpoint::UdpFdNamed(_) => true,
                Endpoint::UdpServer(_) => true,
                Endpoint::UdpServerFd(_) => true,
                Endpoint::UdpServerFdNamed(_) => true,
                Endpoint::Exec(_) => true,
                Endpoint::Cmd(_) => true,
                Endpoint::DummyStream => false,
                Endpoint::DummyDatagrams => false,
                Endpoint::Literal(_) => false,
                Endpoint::LiteralBase64(_) => false,
                Endpoint::UnixConnect(_) => true,
                Endpoint::UnixListen(_) => true,
                Endpoint::AbstractConnect(_) => true,
                Endpoint::AbstractListen(_) => true,
                Endpoint::UnixListenFd(_) => true,
                Endpoint::UnixListenFdNamed(_) => true,
                Endpoint::SeqpacketConnect(_) => true,
                Endpoint::SeqpacketListen(_) => true,
                Endpoint::AbstractSeqpacketConnect(_) => true,
                Endpoint::AbstractSeqpacketListen(_) => true,
                Endpoint::SeqpacketListenFd(_) => true,
                Endpoint::SeqpacketListenFdNamed(_) => true,
                Endpoint::MockStreamSocket(_) => false,
                Endpoint::RegistryStreamListen(_) => false,
                Endpoint::RegistryStreamConnect(_) => false,
                Endpoint::AsyncFd(_) => true,
                Endpoint::SimpleReuserEndpoint(..) => false,
                Endpoint::ReadFile(..) => false,
                Endpoint::WriteFile(..) => false,
                Endpoint::AppendFile(..) => false,
                Endpoint::Random => false,
                Endpoint::Zero => false,
                Endpoint::WriteSplitoff { .. } => false,
                Endpoint::Mirror { .. } => false,
                Endpoint::RegistrySend(_) => false,
                Endpoint::RegistryDatagramListen(_) => false,
                Endpoint::RegistryDatagramConnect(_) => false,
                Endpoint::Tee { .. } => false,
            };
            if do_insert {
                // datagram mode may be patched later
                self.overlays.insert(
                    0,
                    Overlay::Log {
                        datagram_mode: false,
                    },
                )
            }
            do_insert
        }
    }

    fn replace_overlay_with_endpoint(&mut self, index: usize) -> Box<SpecifierStack> {
        let mut switcheroo = Box::new(SpecifierStack {
            innermost: Endpoint::DummyDatagrams, // temporary
            overlays: vec![],                    // temporary
            position: self.position,
        });
        std::mem::swap(self, &mut switcheroo);

        // Preserve overlays specified the one we are replacing
        self.overlays = Vec::from_iter(switcheroo.overlays.drain(index + 1..));
        // Remove the overlay being replaced
        switcheroo.overlays.remove(index);
        switcheroo
    }

    fn maybe_process_reuser(
        &mut self,
        vars: &mut IdentifierGenerator,
        beginnings: &mut Vec<PreparatoryAction>,
    ) -> anyhow::Result<()> {
        let mut the_index = None;
        for (i, ovl) in self.overlays.iter().enumerate() {
            if let Overlay::SimpleReuser = ovl {
                the_index = Some(i);
                break;
            }
        }

        if let Some(i) = the_index {
            let stack_after_reuser = self.replace_overlay_with_endpoint(i);

            let varname = vars.getnewvarname("reuser");
            beginnings.push(PreparatoryAction::CreateSimpleReuserListener {
                varname_for_reuser: varname.clone(),
            });
            self.innermost = Endpoint::SimpleReuserEndpoint(varname, stack_after_reuser);

            // continue substituting other, nested reusers, if any
            self.maybe_process_reuser(vars, beginnings)?;
        }
        Ok(())
    }

    fn maybe_process_writesplitoff(
        &mut self,
        write_splitoff: &mut Option<SpecifierStack>,
        opts: &WebsocatArgs,
    ) -> anyhow::Result<()> {
        let mut the_index = None;
        for (i, ovl) in self.overlays.iter().enumerate() {
            if let Overlay::WriteSplitoff = ovl {
                the_index = Some(i);
                break;
            }
        }

        let Some(the_index) = the_index else {
            return Ok(());
        };
        let Some(write_splitoff_stack) = write_splitoff.take() else {
            anyhow::bail!("`write-splitoff:` overlay specified without accompanying --write-splitoff option or specified multiple times")
        };

        let stack_after_the_splitoff = self.replace_overlay_with_endpoint(the_index);

        let mut read = stack_after_the_splitoff;
        let mut write = Box::new(write_splitoff_stack);

        let chunker_overlay_to_insert = || {
            if opts.binary {
                Overlay::StreamChunks
            } else {
                Overlay::LineChunks
            }
        };

        match (read.provides_socket_type(), write.provides_socket_type()) {
            (SocketType::ByteStream, SocketType::ByteStream) => {}
            (SocketType::ByteStream, SocketType::Datarams) => {
                read.overlays.push(chunker_overlay_to_insert())
            }
            (SocketType::Datarams, SocketType::ByteStream) => {
                write.overlays.push(chunker_overlay_to_insert())
            }
            (SocketType::Datarams, SocketType::Datarams) => {}
            (SocketType::SocketSender, _) | (_, SocketType::SocketSender) => {
                anyhow::bail!("write-splitoff: does not support socketsender socket type")
            }
        }

        self.innermost = Endpoint::WriteSplitoff { read, write };

        // continue processing deeper just to handle possible duplicate errors
        self.maybe_process_writesplitoff(&mut None, opts)?;

        Ok(())
    }

    fn maybe_process_tee(
        &mut self,
        tee: &mut Vec<SpecifierStack>,
        opts: &WebsocatArgs,
    ) -> anyhow::Result<()> {
        let mut the_index = None;
        for (i, ovl) in self.overlays.iter().enumerate() {
            if let Overlay::Tee = ovl {
                the_index = Some(i);
                break;
            }
        }

        let Some(the_index) = the_index else {
            return Ok(());
        };
        if tee.is_empty() {
            warn!("`tee:` overlay specified without accompanying --tee option");
        }

        let stack_after_the_splitoff = self.replace_overlay_with_endpoint(the_index);

        let mut nodes = Vec::with_capacity(tee.len() + 1);

        nodes.push(*stack_after_the_splitoff);
        nodes.append(tee);

        let chunker_overlay_to_insert = || {
            if opts.binary {
                Overlay::StreamChunks
            } else {
                Overlay::LineChunks
            }
        };

        for n in &mut nodes {
            if n.provides_socket_type().is_bstrm() {
                n.overlays.push(chunker_overlay_to_insert());
            }
        }

        self.innermost = Endpoint::Tee { nodes };

        // no need to check for inner `tee:`s, as only one must exist.

        Ok(())
    }

    fn check_required_socket_types(&self, _opts: &WebsocatArgs) -> anyhow::Result<()> {
        enum SocketProvider {
            Endpoint(EndpointDiscriminants),
            Overlay(OverlayDiscriminants),
        }
        impl std::fmt::Debug for SocketProvider {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                match self {
                    Self::Endpoint(x) => x.fmt(f),
                    Self::Overlay(x) => x.fmt(f),
                }
            }
        }

        let mut origin = SocketProvider::Endpoint((&self.innermost).into());
        let mut curtyp = self.innermost.provides_socket_type();

        for ovl in &self.overlays {
            if let Some(rq) = ovl.requires_socket_type() {
                if rq != curtyp {
                    let ovlt: OverlayDiscriminants = ovl.into();
                    anyhow::bail!("{ovlt:?} requires {rq:?} socket type, but {origin:?} provides a {curtyp:?} socket");
                }
            }
            if let Some(pr) = ovl.provides_socket_type() {
                curtyp = pr;
                origin = SocketProvider::Overlay(ovl.into())
            }
        }

        Ok(())
    }
}

// Note: unit tests here is not how tests should typically be done in Websocat4.
// If possible, tests should check user-visible behaviour and mostly use the same CLI as user might use, i.e. be one of the thing like in `tests/`.
// io-less tests is preferred to ioful test, which is preferred to cmd-based test.
//
// Here are relatively simple things - how ports and URLs are parsed, there is no algorithm there, just appropriate usage of a library feature.
// It is unlikely that such thing needs extended, narrow tests.
// Contrast with unit tests in `src/composed_cli.rs` - there is an ad-hoc shift-reduce parser there, and it warrants personalized unit tests.
//
// TODO: maybe migrate the tests to `tests/ioless.rs`, maybe migrade this comment somewhere to `doc/principles.md`.
#[cfg(test)]
mod tests {
    use super::super::types::{SpecifierPosition, SpecifierStack};

    fn ws_url_to_tcp_endpoint(url: &str) -> anyhow::Result<String> {
        let mut stack = SpecifierStack::my_from_str(url.as_ref(), SpecifierPosition::Left)?;
        stack.maybe_splitup_client_ws_endpoint()?;
        Ok(format!("{:?}", stack.innermost))
    }

    #[test]
    fn ws_url_port() {
        let check = |url, expected: &str| {
            assert_eq!(ws_url_to_tcp_endpoint(url).unwrap(), expected, "{url}");
        };
        check("ws://127.0.0.1:1234/", "TcpConnectByIp(127.0.0.1:1234)");
        check("ws://[::1]/", "TcpConnectByIp([::1]:80)");
        check(
            "wss://example.com/",
            r#"TcpConnectByLateHostname { hostname: "example.com:443" }"#,
        );
        check(
            "ws://example.com:/",
            r#"TcpConnectByLateHostname { hostname: "example.com:80" }"#,
        );
    }

    #[test]
    fn ws_url_invalid_port() {
        for url in [
            "ws://127.0.0.1:99999/",
            "ws://[::1]:65536/",
            "wss://example.com:12a/",
        ] {
            let ret = ws_url_to_tcp_endpoint(url);
            assert!(ret.is_err(), "{url} gave {ret:?}");
        }
    }
}
