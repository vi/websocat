use super::types::{Endpoint, OverlayDiscriminants, SocketType, WebsocatInvocation};

#[derive(strum_macros::Display)]
pub enum Lint {
    #[strum(
        to_string = "--oneshot may fail to properly exit process when stdin is used (https://github.com/tokio-rs/tokio/issues/2466). If only stdout is needed, add -u; or add --exit-after-one-session to force exit after serving the connection."
    )]
    StdoutOneshotWithoutExit,
    #[strum(
        to_string = "--global-timeout-ms may fail to properly exit process when stdin is used (https://github.com/tokio-rs/tokio/issues/2466). You may want to also add the --global-timeout-force-exit option."
    )]
    StdoutGlobalTimeoutWithoutExit,
    #[strum(
        to_string = "Listening specifier should be the first specifier (at the left side) in command line. It would server only one connection if found at the right side. Use --oneshot if this is intended"
    )]
    ListenerAtTheWrongSide,
    #[strum(
        to_string = "You have specified separator-related option (--separator or --separator-n or --null-terminated), but Websocat is operating in bytestream-oriented mode where separators are not used. Consider `-t` option or `lines:` overlay."
    )]
    UnusedSeparatorOption,
    #[strum(
        to_string = "--print-ping-rtts and --max-sent-pings have no effect without --ping-interval or --ping-interval-us"
    )]
    PingOptionsWithoutInterval,
    #[strum(
        to_string = "--ping-interval or --ping-interval-us is specified, but there is no WebSocket framing or `pinger:` overlay to send pings"
    )]
    PingIntervalWithoutPinger,
}

impl WebsocatInvocation {
    pub fn lints(&self) -> Vec<Lint> {
        let mut ret = vec![];

        if (matches!(self.stacks.left.innermost, Endpoint::Stdio)
            && !self.opts.unidirectional_reverse)
            || (matches!(self.stacks.right.innermost, Endpoint::Stdio) && !self.opts.unidirectional)
        {
            if self.opts.oneshot && !self.opts.exit_after_one_session {
                ret.push(Lint::StdoutOneshotWithoutExit);
            }

            if self.opts.global_timeout_ms.is_some() && !self.opts.global_timeout_force_exit {
                ret.push(Lint::StdoutGlobalTimeoutWithoutExit);
            }
        }

        if !self.stacks.left.is_multiconn(&self.opts) && self.stacks.right.is_multiconn(&self.opts)
        {
            ret.push(Lint::ListenerAtTheWrongSide);
        }

        if self.opts.ping_interval.is_none()
            && self.opts.ping_interval_us.is_none()
            && (self.opts.print_ping_rtts || self.opts.max_sent_pings.is_some())
        {
            ret.push(Lint::PingOptionsWithoutInterval);
        }

        ret
    }

    pub fn lints2(&self) -> Vec<Lint> {
        let mut ret = vec![];

        if self.session_socket_type() == SocketType::ByteStream
            && (self.opts.separator.is_some()
                || self.opts.separator_n.is_some()
                || self.opts.null_terminated)
        {
            ret.push(Lint::UnusedSeparatorOption)
        }

        if !self.opts.no_fixups
            && (self.opts.ping_interval.is_some() || self.opts.ping_interval_us.is_some())
            && !self
                .stacks
                .left
                .contains_overlay(OverlayDiscriminants::Pinger)
            && !self
                .stacks
                .right
                .contains_overlay(OverlayDiscriminants::Pinger)
        {
            ret.push(Lint::PingIntervalWithoutPinger)
        }

        ret
    }
}
