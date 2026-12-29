//! OS-native TLS connector for local-network eSCL HTTPS (`_uscans._tcp`) scanners.
//!
//! Modern Mopria / AirScan scanners (HP, Canon, Epson, Brother, Fujitsu) advertise `_uscans._tcp`
//! over HTTPS with factory self-signed certificates whose CN/SAN rarely matches the dynamic LAN
//! IPv4/IPv6 address. Rather than bundling OpenSSL or `rustls`, this connector delegates TLS
//! 1.2/1.3 framing to each OS's native TLS stack:
//! - Windows: `secur32.dll` (Schannel SSPI)
//! - macOS: `Security.framework` + `CoreFoundation`
//! - Linux: runtime `dlopen` of `libssl.so.3` / `libssl.so.1.1` / `libssl.so`
//!
//! Self-signed certificates are accepted ONLY for local-network, loopback, link-local, `.local`,
//! or bare single-label hostnames (`is_local_scanner_host`); non-local public hosts enforce full
//! OS CA trust verification.

use std::net::IpAddr;

use rune_http::{IoStream, TlsConnector};

/// Returns `true` when `host` is a loopback, RFC 1918 private, link-local, ULA, `.local` mDNS,
/// or single-label LAN hostname where scanners routinely present factory self-signed certificates.
pub fn is_local_scanner_host(host: &str) -> bool {
    let trimmed = host.trim().trim_start_matches('[').trim_end_matches(']');
    if trimmed.is_empty() {
        return false;
    }
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        return match ip {
            IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
            IpAddr::V6(v6) => {
                v6.is_loopback()
                    || (v6.segments()[0] & 0xfe00) == 0xfc00 // fc00::/7 ULA
                    || (v6.segments()[0] & 0xffc0) == 0xfe80 // fe80::/10 link-local
            }
        };
    }
    let lower = trimmed.to_ascii_lowercase();
    lower == "localhost"
        || lower.ends_with(".local")
        || lower.ends_with(".local.")
        || lower.ends_with(".lan")
        || lower.ends_with(".home")
        || !lower.contains('.')
}

pub(crate) fn is_ip_literal(host: &str) -> bool {
    host.trim().trim_start_matches('[').trim_end_matches(']').parse::<IpAddr>().is_ok()
}

/// Pluggable TLS connector passed to `rune_http::Client::with_tls` for eSCL HTTPS devices.
#[derive(Clone, Copy, Debug, Default)]
pub struct EsclTlsConnector;

impl TlsConnector for EsclTlsConnector {
    fn connect(&self, host: &str, stream: Box<dyn IoStream>) -> rune_http::Result<Box<dyn IoStream>> {
        let allow_self_signed = is_local_scanner_host(host);
        #[cfg(windows)]
        {
            windows_tls::handshake(host, stream, allow_self_signed).map(|s| Box::new(s) as Box<dyn IoStream>)
        }
        #[cfg(target_os = "macos")]
        {
            macos_tls::handshake(host, stream, allow_self_signed).map(|s| Box::new(s) as Box<dyn IoStream>)
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            unix_tls::handshake(host, stream, allow_self_signed).map(|s| Box::new(s) as Box<dyn IoStream>)
        }
        #[cfg(not(any(windows, unix)))]
        {
            let _ = (host, stream, allow_self_signed);
            Err(rune_http::Error::Tls("HTTPS eSCL is not supported on this platform".into()))
        }
    }
}

#[cfg(windows)]
mod windows_tls {
    #![allow(unsafe_code)]

    use std::ffi::c_void;
    use std::io::{self, ErrorKind, Read, Write};
    use std::time::Duration;
    use std::{mem, ptr, slice};

    use rune_http::IoStream;

    use super::is_ip_literal;

    const MAX_ENC_IN: usize = 1024 * 1024;
    const MAX_RENEG_PER_READ: u8 = 8;

    const SCH_CRED_NO_DEFAULT_CREDS: u32 = 0x0000_0010;
    const SCH_CRED_AUTO_CRED_VALIDATION: u32 = 0x0000_0020;
    const SCH_CRED_MANUAL_CRED_VALIDATION: u32 = 0x0000_0008;
    const SCH_CRED_NO_SERVERNAME_CHECK: u32 = 0x0000_0004;
    const SCH_USE_STRONG_CRYPTO: u32 = 0x0040_0000;
    const TLS1_2_CLIENT: u32 = 0x0800;
    const TLS1_3_CLIENT: u32 = 0x2000;

    const ISC_REQ_BASE: u32 = 0x04 | 0x08 | 0x10 | 0x80 | 0x100 | 0x8000 | 0x1_0000;
    const ISC_REQ_MANUAL_CRED_VALIDATION: u32 = 0x0008_0000;

    const SECBUFFER_DATA: u32 = 1;
    const SECBUFFER_TOKEN: u32 = 2;
    const SECBUFFER_MISSING: u32 = 4;
    const SECBUFFER_EXTRA: u32 = 5;
    const SECBUFFER_TRAILER: u32 = 6;
    const SECBUFFER_HEADER: u32 = 7;
    const SECBUFFER_ALERT: u32 = 17;

    const SEC_E_OK: i32 = 0;
    const SEC_I_CONTINUE: i32 = 0x0009_0312;
    const SEC_I_EXPIRED: i32 = 0x0009_0317;
    const SEC_I_INCOMP_CREDS: i32 = 0x0009_0320;
    const SEC_I_RENEGOTIATE: i32 = 0x0009_0321;
    const SEC_E_UNSUP: i32 = 0x8009_0302u32 as i32;
    const SEC_E_INT: i32 = 0x8009_0304u32 as i32;
    const SEC_E_UNK: i32 = 0x8009_030Du32 as i32;
    const SEC_E_INCOMP: i32 = 0x8009_0318u32 as i32;

    const UNISP_NAME: &str = "Microsoft Unified Security Protocol Provider";

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct SecHandle {
        lower: usize,
        upper: usize,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct SecBuffer {
        cb: u32,
        kind: u32,
        pv: *mut c_void,
    }

    #[repr(C)]
    struct SecBufferDesc {
        version: u32,
        count: u32,
        bufs: *mut SecBuffer,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct StreamSizes {
        header: u32,
        trailer: u32,
        max_msg: u32,
        count: u32,
        block: u32,
    }

    #[repr(C)]
    struct SchannelCred {
        version: u32,
        creds: u32,
        pa_cred: *mut *const c_void,
        root_store: *mut c_void,
        mappers: u32,
        aph_mappers: *mut *mut c_void,
        supported_algs: u32,
        palg: *mut u32,
        enabled_protocols: u32,
        min_str: u32,
        max_str: u32,
        lifespan: u32,
        flags: u32,
        format: u32,
    }

    #[repr(C)]
    struct SchCredentials {
        version: u32,
        format: u32,
        creds: u32,
        pa_cred: *mut *const c_void,
        root_store: *mut c_void,
        mappers: u32,
        aph_mappers: *mut *mut c_void,
        lifespan: u32,
        flags: u32,
        tls_param_count: u32,
        tls_params: *mut TlsParameters,
    }

    #[repr(C)]
    struct TlsParameters {
        alpn_count: u32,
        alpn_ids: *mut c_void,
        disabled_protocols: u32,
        disabled_crypto_count: u32,
        disabled_crypto: *mut c_void,
        flags: u32,
    }

    #[link(name = "secur32")]
    unsafe extern "system" {
        fn AcquireCredentialsHandleW(
            p: *const u16,
            pkg: *const u16,
            use_f: u32,
            logon: *const c_void,
            auth: *const c_void,
            gk: *const c_void,
            gka: *const c_void,
            cred: *mut SecHandle,
            exp: *mut i64,
        ) -> i32;
        fn FreeCredentialsHandle(cred: *mut SecHandle) -> i32;
        fn InitializeSecurityContextW(
            cred: *mut SecHandle,
            ctx: *mut SecHandle,
            target: *const u16,
            req: u32,
            r1: u32,
            drep: u32,
            input: *mut SecBufferDesc,
            r2: u32,
            new_ctx: *mut SecHandle,
            output: *mut SecBufferDesc,
            attr: *mut u32,
            exp: *mut i64,
        ) -> i32;
        fn DeleteSecurityContext(ctx: *mut SecHandle) -> i32;
        fn FreeContextBuffer(buf: *mut c_void) -> i32;
        fn QueryContextAttributesW(c: *mut SecHandle, a: u32, o: *mut c_void) -> i32;
        fn EncryptMessage(c: *mut SecHandle, q: u32, m: *mut SecBufferDesc, s: u32) -> i32;
        fn DecryptMessage(c: *mut SecHandle, m: *mut SecBufferDesc, s: u32, q: *mut u32) -> i32;
        fn ApplyControlToken(c: *mut SecHandle, i: *mut SecBufferDesc) -> i32;
    }

    struct Credentials(SecHandle);
    impl Drop for Credentials {
        fn drop(&mut self) {
            unsafe {
                let _ = FreeCredentialsHandle(&raw mut self.0);
            }
        }
    }

    struct SecurityContext(SecHandle);
    impl Drop for SecurityContext {
        fn drop(&mut self) {
            unsafe {
                let _ = DeleteSecurityContext(&raw mut self.0);
            }
        }
    }

    struct ContextBuffer(SecBuffer);
    impl ContextBuffer {
        fn as_bytes(&self) -> &[u8] {
            if self.0.pv.is_null() || self.0.cb == 0 {
                return &[];
            }
            unsafe { slice::from_raw_parts(self.0.pv.cast::<u8>(), self.0.cb as usize) }
        }
    }
    impl Drop for ContextBuffer {
        fn drop(&mut self) {
            if !self.0.pv.is_null() {
                unsafe {
                    let _ = FreeContextBuffer(self.0.pv);
                }
            }
        }
    }

    const fn empty(kind: u32) -> SecBuffer {
        SecBuffer { cb: 0, kind, pv: ptr::null_mut() }
    }

    fn desc(b: &mut [SecBuffer]) -> SecBufferDesc {
        SecBufferDesc { version: 0, count: b.len() as u32, bufs: b.as_mut_ptr() }
    }

    fn sbuf(kind: u32, b: &mut [u8]) -> io::Result<SecBuffer> {
        let cb = u32::try_from(b.len()).map_err(|_| io::Error::other("TLS buffer overflow"))?;
        Ok(SecBuffer {
            cb,
            kind,
            pv: if cb != 0 { b.as_mut_ptr().cast() } else { ptr::null_mut() },
        })
    }

    fn acquire_credentials(allow_self_signed: bool) -> io::Result<Credentials> {
        let pkg: Vec<u16> = UNISP_NAME.encode_utf16().chain(Some(0)).collect();
        let flags = if allow_self_signed {
            SCH_CRED_NO_DEFAULT_CREDS | SCH_CRED_MANUAL_CRED_VALIDATION | SCH_CRED_NO_SERVERNAME_CHECK | SCH_USE_STRONG_CRYPTO
        } else {
            SCH_CRED_NO_DEFAULT_CREDS | SCH_CRED_AUTO_CRED_VALIDATION | SCH_USE_STRONG_CRYPTO
        };
        let call = |auth: *const c_void| -> Result<Credentials, i32> {
            let mut h = SecHandle::default();
            let rc = unsafe { AcquireCredentialsHandleW(ptr::null(), pkg.as_ptr(), 2, ptr::null(), auth, ptr::null(), ptr::null(), &raw mut h, ptr::null_mut()) };
            if rc == SEC_E_OK { Ok(Credentials(h)) } else { Err(rc) }
        };
        let (mut tls, mut v5): (TlsParameters, SchCredentials) = unsafe { mem::zeroed() };
        tls.disabled_protocols = !(TLS1_2_CLIENT | TLS1_3_CLIENT);
        v5.version = 5;
        v5.flags = flags;
        v5.tls_param_count = 1;
        v5.tls_params = &raw mut tls;
        call((&raw const v5).cast())
            .or_else(|rc| match rc {
                SEC_E_UNSUP | SEC_E_UNK | SEC_E_INT => {
                    let mut v4: SchannelCred = unsafe { mem::zeroed() };
                    v4.version = 4;
                    v4.enabled_protocols = TLS1_2_CLIENT;
                    v4.flags = flags;
                    call((&raw const v4).cast())
                }
                _ => Err(rc),
            })
            .map_err(io::Error::from_raw_os_error)
    }

    pub struct SchannelStream {
        context: SecurityContext,
        cred: Credentials,
        stream: Box<dyn IoStream>,
        domain: Vec<u16>,
        use_sni: bool,
        req_flags: u32,
        sizes: StreamSizes,
        peer_eof: bool,
        enc_in: Vec<u8>,
        dec_in: Vec<u8>,
        out_buf: Vec<u8>,
    }

    pub fn handshake(host: &str, stream: Box<dyn IoStream>, allow_self_signed: bool) -> rune_http::Result<SchannelStream> {
        if host.contains('\0') {
            return Err(rune_http::Error::Tls("TLS host contains NUL byte".into()));
        }
        let mut cred = acquire_credentials(allow_self_signed).map_err(|e| rune_http::Error::Tls(format!("Schannel credentials: {e}")))?;
        let domain: Vec<u16> = host.encode_utf16().chain(Some(0)).collect();
        let use_sni = !is_ip_literal(host);
        let req_flags = if allow_self_signed { ISC_REQ_BASE | ISC_REQ_MANUAL_CRED_VALIDATION } else { ISC_REQ_BASE };
        let target = if use_sni { domain.as_ptr() } else { ptr::null() };
        let mut raw_ctx = SecHandle::default();
        let mut out = [empty(SECBUFFER_TOKEN), empty(SECBUFFER_ALERT), empty(0)];
        let mut out_d = desc(&mut out);
        let mut attr = 0u32;
        let rc = unsafe {
            InitializeSecurityContextW(
                &raw mut cred.0,
                ptr::null_mut(),
                target,
                req_flags,
                0,
                0,
                ptr::null_mut(),
                0,
                &raw mut raw_ctx,
                &raw mut out_d,
                &raw mut attr,
                ptr::null_mut(),
            )
        };
        let [tok, _alert, _extra] = out.map(ContextBuffer);
        if rc != SEC_I_CONTINUE {
            return Err(rune_http::Error::Tls(format!("Schannel ClientHello failed: {}", io::Error::from_raw_os_error(rc))));
        }
        let mut s = SchannelStream {
            context: SecurityContext(raw_ctx),
            cred,
            stream,
            domain,
            use_sni,
            req_flags,
            sizes: StreamSizes::default(),
            peer_eof: false,
            enc_in: Vec::new(),
            dec_in: Vec::new(),
            out_buf: tok.as_bytes().to_vec(),
        };
        s.run_handshake().map_err(|e| rune_http::Error::Tls(format!("Schannel handshake: {e}")))?;
        Ok(s)
    }

    impl SchannelStream {
        fn flush_out(&mut self) -> io::Result<()> {
            while !self.out_buf.is_empty() {
                match self.stream.write(&self.out_buf) {
                    Ok(0) => return Err(io::Error::new(ErrorKind::WriteZero, "TLS write zero")),
                    Ok(n) => {
                        self.out_buf.drain(..n);
                    }
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e),
                }
            }
            self.stream.flush()
        }

        fn read_more(&mut self, min_bytes: usize) -> io::Result<usize> {
            let cap = MAX_ENC_IN.saturating_sub(self.enc_in.len());
            if cap == 0 {
                return Err(io::Error::other("TLS input buffer exceeded"));
            }
            let old = self.enc_in.len();
            let want = min_bytes.clamp(4096, 16 * 1024).min(cap);
            self.enc_in.resize(old + want, 0);
            let res = loop {
                match self.stream.read(&mut self.enc_in[old..]) {
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    r => break r,
                }
            };
            let n = res?;
            self.enc_in.truncate(old + n);
            Ok(n)
        }

        fn run_handshake(&mut self) -> io::Result<()> {
            let mut need_read = 1usize;
            loop {
                self.flush_out()?;
                if need_read > 0 && self.read_more(need_read)? == 0 {
                    return Err(io::Error::new(ErrorKind::UnexpectedEof, "EOF during TLS handshake"));
                }
                let in_len = self.enc_in.len();
                let mut in_b = [sbuf(SECBUFFER_TOKEN, &mut self.enc_in)?, empty(0)];
                let mut in_d = desc(&mut in_b);
                let mut out_b = [empty(SECBUFFER_TOKEN), empty(SECBUFFER_ALERT), empty(0)];
                let mut out_d = desc(&mut out_b);
                let mut attr = 0u32;
                let target = if self.use_sni { self.domain.as_ptr() } else { ptr::null() };
                let rc = unsafe {
                    InitializeSecurityContextW(
                        &raw mut self.cred.0,
                        &raw mut self.context.0,
                        target,
                        self.req_flags,
                        0,
                        0,
                        &raw mut in_d,
                        0,
                        ptr::null_mut(),
                        &raw mut out_d,
                        &raw mut attr,
                        ptr::null_mut(),
                    )
                };
                let [tok, _alert, _extra] = out_b.map(ContextBuffer);
                if rc == SEC_E_INCOMP {
                    need_read = in_b.iter().find(|b| b.kind == SECBUFFER_MISSING).map_or(1, |b| (b.cb as usize).max(1));
                    continue;
                }
                let extra = in_b.iter().find(|b| b.kind == SECBUFFER_EXTRA).map_or(0, |b| b.cb as usize);
                let consumed = in_len.saturating_sub(extra);
                self.enc_in.drain(..consumed);
                self.out_buf.extend_from_slice(tok.as_bytes());
                match rc {
                    SEC_E_OK => {
                        self.flush_out()?;
                        let mut sizes = StreamSizes::default();
                        let qrc = unsafe { QueryContextAttributesW(&raw mut self.context.0, 4, (&raw mut sizes).cast()) };
                        if qrc != SEC_E_OK {
                            return Err(io::Error::from_raw_os_error(qrc));
                        }
                        self.sizes = sizes;
                        return Ok(());
                    }
                    SEC_I_CONTINUE => {
                        need_read = usize::from(self.enc_in.is_empty());
                    }
                    SEC_I_INCOMP_CREDS => {
                        need_read = 0;
                    }
                    err => return Err(io::Error::from_raw_os_error(err)),
                }
            }
        }
    }

    impl Read for SchannelStream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if buf.is_empty() {
                return Ok(0);
            }
            let mut renegs = 0u8;
            loop {
                if !self.dec_in.is_empty() {
                    let n = buf.len().min(self.dec_in.len());
                    buf[..n].copy_from_slice(&self.dec_in[..n]);
                    self.dec_in.drain(..n);
                    return Ok(n);
                }
                if self.peer_eof {
                    return Ok(0);
                }
                if self.enc_in.is_empty() {
                    if self.read_more(1)? == 0 {
                        // Many embedded scanner HTTP servers close TCP cleanly after Content-Length without close_notify.
                        self.peer_eof = true;
                        return Ok(0);
                    }
                }
                let in_len = self.enc_in.len();
                let mut bufs = [sbuf(SECBUFFER_DATA, &mut self.enc_in)?, empty(0), empty(0), empty(0)];
                let mut bd = desc(&mut bufs);
                let rc = unsafe { DecryptMessage(&raw mut self.context.0, &raw mut bd, 0, ptr::null_mut()) };
                match rc {
                    SEC_E_INCOMP => {
                        let need = bufs.iter().find(|b| b.kind == SECBUFFER_MISSING).map_or(1, |b| (b.cb as usize).max(1));
                        if self.read_more(need)? == 0 {
                            self.peer_eof = true;
                            return Ok(0);
                        }
                    }
                    SEC_E_OK | SEC_I_RENEGOTIATE | SEC_I_EXPIRED => {
                        let data_slice = bufs.iter().find(|b| b.kind == SECBUFFER_DATA && !b.pv.is_null() && b.cb > 0).map(|b| {
                            let start = b.pv as usize - self.enc_in.as_ptr() as usize;
                            (start, b.cb as usize)
                        });
                        let extra_len = bufs.iter().find(|b| b.kind == SECBUFFER_EXTRA).map_or(0, |b| b.cb as usize);
                        if let Some((start, len)) = data_slice {
                            self.dec_in.extend_from_slice(&self.enc_in[start..start + len]);
                        }
                        let consumed = in_len.saturating_sub(extra_len);
                        self.enc_in.drain(..consumed);
                        if rc == SEC_I_EXPIRED {
                            self.peer_eof = true;
                        } else if rc == SEC_I_RENEGOTIATE {
                            renegs = renegs.saturating_add(1);
                            if renegs > MAX_RENEG_PER_READ {
                                return Err(io::Error::other("too many TLS renegotiations"));
                            }
                            self.run_handshake()?;
                        }
                    }
                    err => return Err(io::Error::from_raw_os_error(err)),
                }
            }
        }
    }

    impl Write for SchannelStream {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if buf.is_empty() {
                return Ok(0);
            }
            let max_chunk = (self.sizes.max_msg as usize).max(1024);
            let n = buf.len().min(max_chunk);
            let hdr = self.sizes.header as usize;
            let trl = self.sizes.trailer as usize;
            let mut record = vec![0u8; hdr + n + trl];
            record[hdr..hdr + n].copy_from_slice(&buf[..n]);
            let (h_slice, rest) = record.split_at_mut(hdr);
            let (d_slice, t_slice) = rest.split_at_mut(n);
            let mut bufs = [
                sbuf(SECBUFFER_HEADER, h_slice)?,
                sbuf(SECBUFFER_DATA, d_slice)?,
                sbuf(SECBUFFER_TRAILER, t_slice)?,
                empty(0),
            ];
            let mut bd = desc(&mut bufs);
            let rc = unsafe { EncryptMessage(&raw mut self.context.0, 0, &raw mut bd, 0) };
            if rc != SEC_E_OK {
                return Err(io::Error::from_raw_os_error(rc));
            }
            let total = bufs[0].cb as usize + bufs[1].cb as usize + bufs[2].cb as usize;
            self.out_buf.extend_from_slice(&record[..total]);
            self.flush_out()?;
            Ok(n)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.flush_out()
        }
    }

    impl IoStream for SchannelStream {
        fn set_read_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
            self.stream.set_read_timeout(timeout)
        }
        fn set_write_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
            self.stream.set_write_timeout(timeout)
        }
    }

    impl Drop for SchannelStream {
        fn drop(&mut self) {
            let mut shutdown_tok = 1u32.to_ne_bytes(); // SCHANNEL_SHUTDOWN
            if let Ok(sb) = sbuf(SECBUFFER_TOKEN, &mut shutdown_tok) {
                let mut bufs = [sb];
                let mut bd = desc(&mut bufs);
                unsafe {
                    let _ = ApplyControlToken(&raw mut self.context.0, &raw mut bd);
                }
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod macos_tls {
    #![allow(unsafe_code, non_upper_case_globals)]

    use std::ffi::{c_char, c_int, c_void};
    use std::io::{self, ErrorKind, Read, Write};
    use std::ptr;
    use std::time::Duration;

    use rune_http::IoStream;

    use super::is_ip_literal;

    type OSStatus = i32;
    enum CFString {}
    enum SSLContext {}
    enum SecTrust {}
    enum SecPolicy {}

    const kCFStringEncodingUTF8: u32 = 0x0800_0100;
    const errSecSuccess: OSStatus = 0;
    const errSecIO: OSStatus = -36;
    const errSSLWouldBlock: OSStatus = -9803;
    const errSSLClosedGraceful: OSStatus = -9805;
    const errSSLClosedNoNotify: OSStatus = -9816;
    const errSSLPeerAuthCompleted: OSStatus = -9841;
    const kSSLClientSide: c_int = 1;
    const kSSLStreamType: c_int = 0;
    const kTLSProtocol12: c_int = 8;
    const kSSLSessionOptionBreakOnServerAuth: c_int = 0;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRelease(cf: *const c_void);
        fn CFStringCreateWithBytes(a: *const c_void, b: *const u8, l: isize, e: u32, ext: u8) -> *const CFString;
    }

    #[link(name = "Security", kind = "framework")]
    unsafe extern "C" {
        fn SSLCreateContext(a: *const c_void, side: c_int, kind: c_int) -> *mut SSLContext;
        fn SSLSetIOFuncs(
            c: *mut SSLContext,
            r: unsafe extern "C" fn(*const c_void, *mut c_void, *mut usize) -> OSStatus,
            w: unsafe extern "C" fn(*const c_void, *const c_void, *mut usize) -> OSStatus,
        ) -> OSStatus;
        fn SSLSetConnection(c: *mut SSLContext, conn: *const c_void) -> OSStatus;
        fn SSLSetProtocolVersionMin(c: *mut SSLContext, min: c_int) -> OSStatus;
        fn SSLSetPeerDomainName(c: *mut SSLContext, name: *const c_char, len: usize) -> OSStatus;
        fn SSLSetSessionOption(c: *mut SSLContext, opt: c_int, val: u8) -> OSStatus;
        fn SSLHandshake(c: *mut SSLContext) -> OSStatus;
        fn SSLCopyPeerTrust(c: *mut SSLContext, t: *mut *mut SecTrust) -> OSStatus;
        fn SSLRead(c: *mut SSLContext, d: *mut c_void, n: usize, out: *mut usize) -> OSStatus;
        fn SSLWrite(c: *mut SSLContext, d: *const c_void, n: usize, out: *mut usize) -> OSStatus;
        fn SSLClose(c: *mut SSLContext) -> OSStatus;
        fn SecPolicyCreateSSL(server: u8, host: *const CFString) -> *mut SecPolicy;
        fn SecTrustSetPolicies(trust: *mut SecTrust, policies: *const c_void) -> OSStatus;
        fn SecTrustEvaluateWithError(t: *mut SecTrust, err: *mut *mut c_void) -> bool;
    }

    struct IoBox {
        stream: Box<dyn IoStream>,
        last_err: Option<io::Error>,
    }

    unsafe extern "C" fn ssl_read_cb(conn: *const c_void, data: *mut c_void, len: *mut usize) -> OSStatus {
        let io_box = unsafe { &mut *(conn as *mut IoBox) };
        let want = unsafe { *len };
        let slice = unsafe { std::slice::from_raw_parts_mut(data.cast::<u8>(), want) };
        let mut total = 0usize;
        while total < want {
            match io_box.stream.read(&mut slice[total..]) {
                Ok(0) => {
                    unsafe { *len = total };
                    return if total > 0 { errSecSuccess } else { errSSLClosedGraceful };
                }
                Ok(n) => total += n,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    unsafe { *len = total };
                    return errSSLWouldBlock;
                }
                Err(e) => {
                    io_box.last_err = Some(e);
                    unsafe { *len = total };
                    return errSecIO;
                }
            }
        }
        unsafe { *len = total };
        errSecSuccess
    }

    unsafe extern "C" fn ssl_write_cb(conn: *const c_void, data: *const c_void, len: *mut usize) -> OSStatus {
        let io_box = unsafe { &mut *(conn as *mut IoBox) };
        let want = unsafe { *len };
        let slice = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), want) };
        let mut total = 0usize;
        while total < want {
            match io_box.stream.write(&slice[total..]) {
                Ok(0) => {
                    unsafe { *len = total };
                    return errSecIO;
                }
                Ok(n) => total += n,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    unsafe { *len = total };
                    return errSSLWouldBlock;
                }
                Err(e) => {
                    io_box.last_err = Some(e);
                    unsafe { *len = total };
                    return errSecIO;
                }
            }
        }
        unsafe { *len = total };
        errSecSuccess
    }

    pub struct MacTlsStream {
        ctx: *mut SSLContext,
        io_box: Box<IoBox>,
    }

    unsafe impl Send for MacTlsStream {}

    pub fn handshake(host: &str, stream: Box<dyn IoStream>, allow_self_signed: bool) -> rune_http::Result<MacTlsStream> {
        let ctx = unsafe { SSLCreateContext(ptr::null(), kSSLClientSide, kSSLStreamType) };
        if ctx.is_null() {
            return Err(rune_http::Error::Tls("SSLCreateContext failed".into()));
        }
        let io_box = Box::new(IoBox { stream, last_err: None });
        let mut s = MacTlsStream { ctx, io_box };
        unsafe {
            let conn = (&raw mut *s.io_box).cast::<c_void>();
            if SSLSetIOFuncs(s.ctx, ssl_read_cb, ssl_write_cb) != errSecSuccess
                || SSLSetConnection(s.ctx, conn) != errSecSuccess
                || SSLSetProtocolVersionMin(s.ctx, kTLSProtocol12) != errSecSuccess
                || SSLSetSessionOption(s.ctx, kSSLSessionOptionBreakOnServerAuth, 1) != errSecSuccess
            {
                return Err(rune_http::Error::Tls("failed configuring macOS SecureTransport".into()));
            }
            if !is_ip_literal(host) {
                let _ = SSLSetPeerDomainName(s.ctx, host.as_ptr().cast::<c_char>(), host.len());
            }
            loop {
                let rc = SSLHandshake(s.ctx);
                if rc == errSecSuccess {
                    break;
                } else if rc == errSSLPeerAuthCompleted {
                    if !allow_self_signed {
                        let mut trust: *mut SecTrust = ptr::null_mut();
                        if SSLCopyPeerTrust(s.ctx, &raw mut trust) != errSecSuccess || trust.is_null() {
                            return Err(rune_http::Error::Tls("missing peer trust".into()));
                        }
                        let cf_host = CFStringCreateWithBytes(ptr::null(), host.as_ptr(), host.len() as isize, kCFStringEncodingUTF8, 0);
                        let policy = SecPolicyCreateSSL(1, cf_host);
                        let _ = SecTrustSetPolicies(trust, policy.cast());
                        let mut cf_err: *mut c_void = ptr::null_mut();
                        let ok = SecTrustEvaluateWithError(trust, &raw mut cf_err);
                        if !cf_err.is_null() { CFRelease(cf_err); }
                        if !policy.is_null() { CFRelease(policy.cast()); }
                        if !cf_host.is_null() { CFRelease(cf_host.cast()); }
                        CFRelease(trust.cast());
                        if !ok {
                            return Err(rune_http::Error::Tls("macOS SecTrust certificate verification failed".into()));
                        }
                    }
                } else if rc == errSSLWouldBlock {
                    continue;
                } else {
                    return Err(rune_http::Error::Tls(format!("macOS SSLHandshake failed ({rc})")));
                }
            }
        }
        Ok(s)
    }

    impl Read for MacTlsStream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let mut processed = 0usize;
            let rc = unsafe { SSLRead(self.ctx, buf.as_mut_ptr().cast(), buf.len(), &raw mut processed) };
            match rc {
                errSecSuccess => Ok(processed),
                errSSLClosedGraceful | errSSLClosedNoNotify => Ok(processed),
                _ if processed > 0 => Ok(processed),
                _ => Err(self.io_box.last_err.take().unwrap_or_else(|| io::Error::other(format!("SSLRead failed ({rc})")))),
            }
        }
    }

    impl Write for MacTlsStream {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let mut processed = 0usize;
            let rc = unsafe { SSLWrite(self.ctx, buf.as_ptr().cast(), buf.len(), &raw mut processed) };
            if rc == errSecSuccess || processed > 0 {
                Ok(processed)
            } else {
                Err(self.io_box.last_err.take().unwrap_or_else(|| io::Error::other(format!("SSLWrite failed ({rc})"))))
            }
        }
        fn flush(&mut self) -> io::Result<()> {
            self.io_box.stream.flush()
        }
    }

    impl IoStream for MacTlsStream {
        fn set_read_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
            self.io_box.stream.set_read_timeout(timeout)
        }
        fn set_write_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
            self.io_box.stream.set_write_timeout(timeout)
        }
    }

    impl Drop for MacTlsStream {
        fn drop(&mut self) {
            unsafe {
                let _ = SSLClose(self.ctx);
                CFRelease(self.ctx.cast());
            }
        }
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod unix_tls {
    #![allow(unsafe_code)]

    use std::ffi::{CStr, CString, c_char, c_int, c_long, c_void};
    use std::io::{self, ErrorKind, Read, Write};
    use std::mem::transmute_copy;
    use std::ptr;
    use std::sync::OnceLock;
    use std::time::Duration;

    use rune_http::IoStream;

    use super::is_ip_literal;

    const SSL_VERIFY_NONE: c_int = 0;
    const SSL_VERIFY_PEER: c_int = 1;
    const SSL_CTRL_SET_TLSEXT_HOSTNAME: c_int = 55;
    const SSL_CTRL_SET_MIN_PROTO_VERSION: c_int = 123;
    const TLSEXT_NAMETYPE_HOST_NAME: c_long = 0;
    const TLS1_2_VERSION: c_long = 0x0303;
    const SSL_ERROR_ZERO_RETURN: c_int = 6;
    const BIO_TYPE_SOURCE_SINK: c_int = 0x0400;
    const BIO_TYPE_SHINSCAN: c_int = BIO_TYPE_SOURCE_SINK | 0x71;
    const BIO_CTRL_FLUSH: c_int = 11;

    enum SslMethod {}
    enum SslCtx {}
    enum Ssl {}
    enum BioMethod {}
    enum Bio {}

    type BioWriteFn = unsafe extern "C" fn(*mut Bio, *const c_char, c_int) -> c_int;
    type BioReadFn = unsafe extern "C" fn(*mut Bio, *mut c_char, c_int) -> c_int;
    type BioCtrlFn = unsafe extern "C" fn(*mut Bio, c_int, c_long, *mut c_void) -> c_long;

    struct OpenSsl {
        tls_client_method: unsafe extern "C" fn() -> *const SslMethod,
        ssl_ctx_new: unsafe extern "C" fn(*const SslMethod) -> *mut SslCtx,
        ssl_ctx_free: unsafe extern "C" fn(*mut SslCtx),
        ssl_ctx_set_default_verify_paths: unsafe extern "C" fn(*mut SslCtx) -> c_int,
        ssl_ctx_set_verify: unsafe extern "C" fn(*mut SslCtx, c_int, Option<unsafe extern "C" fn(c_int, *mut c_void) -> c_int>),
        ssl_ctx_ctrl: unsafe extern "C" fn(*mut SslCtx, c_int, c_long, *mut c_void) -> c_long,
        ssl_new: unsafe extern "C" fn(*mut SslCtx) -> *mut Ssl,
        ssl_free: unsafe extern "C" fn(*mut Ssl),
        ssl_set_bio: unsafe extern "C" fn(*mut Ssl, *mut Bio, *mut Bio),
        ssl_set1_host: unsafe extern "C" fn(*mut Ssl, *const c_char) -> c_int,
        ssl_ctrl: unsafe extern "C" fn(*mut Ssl, c_int, c_long, *mut c_void) -> c_long,
        ssl_connect: unsafe extern "C" fn(*mut Ssl) -> c_int,
        ssl_read: unsafe extern "C" fn(*mut Ssl, *mut c_void, c_int) -> c_int,
        ssl_write: unsafe extern "C" fn(*mut Ssl, *const c_void, c_int) -> c_int,
        ssl_get_error: unsafe extern "C" fn(*const Ssl, c_int) -> c_int,
        bio_meth_new: unsafe extern "C" fn(c_int, *const c_char) -> *mut BioMethod,
        bio_meth_set_write: unsafe extern "C" fn(*mut BioMethod, BioWriteFn) -> c_int,
        bio_meth_set_read: unsafe extern "C" fn(*mut BioMethod, BioReadFn) -> c_int,
        bio_meth_set_ctrl: unsafe extern "C" fn(*mut BioMethod, BioCtrlFn) -> c_int,
        bio_new: unsafe extern "C" fn(*const BioMethod) -> *mut Bio,
        bio_set_data: unsafe extern "C" fn(*mut Bio, *mut c_void),
        bio_get_data: unsafe extern "C" fn(*mut Bio) -> *mut c_void,
        bio_set_init: unsafe extern "C" fn(*mut Bio, c_int),
    }

    struct OpenSslState {
        api: OpenSsl,
        bio_method: *mut BioMethod,
    }
    unsafe impl Send for OpenSslState {}
    unsafe impl Sync for OpenSslState {}

    static OPENSSL: OnceLock<Result<OpenSslState, String>> = OnceLock::new();

    struct IoBox {
        stream: Box<dyn IoStream>,
        last_err: Option<io::Error>,
    }

    unsafe extern "C" fn bio_read(bio: *mut Bio, out: *mut c_char, len: c_int) -> c_int {
        let Ok(st) = OPENSSL.get().expect("openssl initialized") else { return -1 };
        let data = unsafe { (st.api.bio_get_data)(bio) } as *mut IoBox;
        if data.is_null() || len <= 0 {
            return -1;
        }
        let io_box = unsafe { &mut *data };
        let slice = unsafe { std::slice::from_raw_parts_mut(out.cast::<u8>(), len as usize) };
        loop {
            match io_box.stream.read(slice) {
                Ok(n) => return n as c_int,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => {
                    io_box.last_err = Some(e);
                    return -1;
                }
            }
        }
    }

    unsafe extern "C" fn bio_write(bio: *mut Bio, input: *const c_char, len: c_int) -> c_int {
        let Ok(st) = OPENSSL.get().expect("openssl initialized") else { return -1 };
        let data = unsafe { (st.api.bio_get_data)(bio) } as *mut IoBox;
        if data.is_null() || len <= 0 {
            return -1;
        }
        let io_box = unsafe { &mut *data };
        let slice = unsafe { std::slice::from_raw_parts(input.cast::<u8>(), len as usize) };
        loop {
            match io_box.stream.write(slice) {
                Ok(n) => return n as c_int,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => {
                    io_box.last_err = Some(e);
                    return -1;
                }
            }
        }
    }

    unsafe extern "C" fn bio_ctrl(bio: *mut Bio, cmd: c_int, _num: c_long, _ptr: *mut c_void) -> c_long {
        if cmd == BIO_CTRL_FLUSH {
            if let Some(Ok(st)) = OPENSSL.get() {
                let data = unsafe { (st.api.bio_get_data)(bio) } as *mut IoBox;
                if !data.is_null() {
                    let _ = unsafe { (&mut *data).stream.flush() };
                }
            }
            1
        } else {
            0
        }
    }

    fn load_openssl() -> Result<&'static OpenSslState, String> {
        OPENSSL
            .get_or_init(|| unsafe {
                let mut ssl = ptr::null_mut();
                for name in [c"libssl.so.3", c"libssl.so.1.1", c"libssl.so"] {
                    ssl = libc::dlopen(name.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
                    if !ssl.is_null() {
                        break;
                    }
                }
                if ssl.is_null() {
                    return Err("OpenSSL (libssl.so.3 / libssl.so.1.1) not found on this system".into());
                }
                let mut crypto = ptr::null_mut();
                for name in [c"libcrypto.so.3", c"libcrypto.so.1.1", c"libcrypto.so"] {
                    crypto = libc::dlopen(name.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
                    if !crypto.is_null() {
                        break;
                    }
                }
                unsafe fn sym<T: Copy>(a: *mut c_void, b: *mut c_void, n: &CStr) -> Result<T, String> {
                    let mut p = unsafe { libc::dlsym(a, n.as_ptr()) };
                    if p.is_null() && !b.is_null() {
                        p = unsafe { libc::dlsym(b, n.as_ptr()) };
                    }
                    if p.is_null() {
                        return Err(format!("missing OpenSSL symbol {:?}", n));
                    }
                    Ok(unsafe { transmute_copy::<*mut c_void, T>(&p) })
                }
                let api = OpenSsl {
                    tls_client_method: sym(ssl, crypto, c"TLS_client_method")?,
                    ssl_ctx_new: sym(ssl, crypto, c"SSL_CTX_new")?,
                    ssl_ctx_free: sym(ssl, crypto, c"SSL_CTX_free")?,
                    ssl_ctx_set_default_verify_paths: sym(ssl, crypto, c"SSL_CTX_set_default_verify_paths")?,
                    ssl_ctx_set_verify: sym(ssl, crypto, c"SSL_CTX_set_verify")?,
                    ssl_ctx_ctrl: sym(ssl, crypto, c"SSL_CTX_ctrl")?,
                    ssl_new: sym(ssl, crypto, c"SSL_new")?,
                    ssl_free: sym(ssl, crypto, c"SSL_free")?,
                    ssl_set_bio: sym(ssl, crypto, c"SSL_set_bio")?,
                    ssl_set1_host: sym(ssl, crypto, c"SSL_set1_host")?,
                    ssl_ctrl: sym(ssl, crypto, c"SSL_ctrl")?,
                    ssl_connect: sym(ssl, crypto, c"SSL_connect")?,
                    ssl_read: sym(ssl, crypto, c"SSL_read")?,
                    ssl_write: sym(ssl, crypto, c"SSL_write")?,
                    ssl_get_error: sym(ssl, crypto, c"SSL_get_error")?,
                    bio_meth_new: sym(ssl, crypto, c"BIO_meth_new")?,
                    bio_meth_set_write: sym(ssl, crypto, c"BIO_meth_set_write")?,
                    bio_meth_set_read: sym(ssl, crypto, c"BIO_meth_set_read")?,
                    bio_meth_set_ctrl: sym(ssl, crypto, c"BIO_meth_set_ctrl")?,
                    bio_new: sym(ssl, crypto, c"BIO_new")?,
                    bio_set_data: sym(ssl, crypto, c"BIO_set_data")?,
                    bio_get_data: sym(ssl, crypto, c"BIO_get_data")?,
                    bio_set_init: sym(ssl, crypto, c"BIO_set_init")?,
                };
                let bm = (api.bio_meth_new)(BIO_TYPE_SHINSCAN, c"shinscan-escl".as_ptr());
                if bm.is_null() {
                    return Err("BIO_meth_new failed".into());
                }
                (api.bio_meth_set_read)(bm, bio_read);
                (api.bio_meth_set_write)(bm, bio_write);
                (api.bio_meth_set_ctrl)(bm, bio_ctrl);
                Ok(OpenSslState { api, bio_method: bm })
            })
            .as_ref()
            .map_err(Clone::clone)
    }

    pub struct UnixTlsStream {
        st: &'static OpenSslState,
        ctx: *mut SslCtx,
        ssl: *mut Ssl,
        io_box: Box<IoBox>,
    }

    unsafe impl Send for UnixTlsStream {}

    pub fn handshake(host: &str, stream: Box<dyn IoStream>, allow_self_signed: bool) -> rune_http::Result<UnixTlsStream> {
        let st = load_openssl().map_err(rune_http::Error::Tls)?;
        let c_host = CString::new(host).map_err(|_| rune_http::Error::Tls("TLS host contains NUL byte".into()))?;
        unsafe {
            let ctx = (st.api.ssl_ctx_new)((st.api.tls_client_method)());
            if ctx.is_null() {
                return Err(rune_http::Error::Tls("SSL_CTX_new failed".into()));
            }
            (st.api.ssl_ctx_ctrl)(ctx, SSL_CTRL_SET_MIN_PROTO_VERSION, TLS1_2_VERSION, ptr::null_mut());
            if allow_self_signed {
                (st.api.ssl_ctx_set_verify)(ctx, SSL_VERIFY_NONE, None);
            } else {
                (st.api.ssl_ctx_set_default_verify_paths)(ctx);
                (st.api.ssl_ctx_set_verify)(ctx, SSL_VERIFY_PEER, None);
            }
            let ssl = (st.api.ssl_new)(ctx);
            if ssl.is_null() {
                (st.api.ssl_ctx_free)(ctx);
                return Err(rune_http::Error::Tls("SSL_new failed".into()));
            }
            let mut io_box = Box::new(IoBox { stream, last_err: None });
            let bio = (st.api.bio_new)(st.bio_method);
            if bio.is_null() {
                (st.api.ssl_free)(ssl);
                (st.api.ssl_ctx_free)(ctx);
                return Err(rune_http::Error::Tls("BIO_new failed".into()));
            }
            (st.api.bio_set_data)(bio, (&raw mut *io_box).cast());
            (st.api.bio_set_init)(bio, 1);
            (st.api.ssl_set_bio)(ssl, bio, bio);
            if !is_ip_literal(host) {
                (st.api.ssl_ctrl)(ssl, SSL_CTRL_SET_TLSEXT_HOSTNAME, TLSEXT_NAMETYPE_HOST_NAME, c_host.as_ptr() as *mut c_void);
                if !allow_self_signed {
                    (st.api.ssl_set1_host)(ssl, c_host.as_ptr());
                }
            }
            let out = UnixTlsStream { st, ctx, ssl, io_box };
            if (st.api.ssl_connect)(out.ssl) != 1 {
                return Err(rune_http::Error::Tls("OpenSSL SSL_connect failed".into()));
            }
            Ok(out)
        }
    }

    impl Read for UnixTlsStream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let cap = buf.len().min(c_int::MAX as usize) as c_int;
            let rc = unsafe { (self.st.api.ssl_read)(self.ssl, buf.as_mut_ptr().cast(), cap) };
            if rc > 0 {
                Ok(rc as usize)
            } else {
                let err = unsafe { (self.st.api.ssl_get_error)(self.ssl, rc) };
                if rc == 0 || err == SSL_ERROR_ZERO_RETURN {
                    Ok(0)
                } else {
                    Err(self.io_box.last_err.take().unwrap_or_else(|| io::Error::other(format!("SSL_read failed ({err})"))))
                }
            }
        }
    }

    impl Write for UnixTlsStream {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let cap = buf.len().min(c_int::MAX as usize) as c_int;
            let rc = unsafe { (self.st.api.ssl_write)(self.ssl, buf.as_ptr().cast(), cap) };
            if rc > 0 {
                Ok(rc as usize)
            } else {
                Err(self.io_box.last_err.take().unwrap_or_else(|| io::Error::other("SSL_write failed")))
            }
        }
        fn flush(&mut self) -> io::Result<()> {
            self.io_box.stream.flush()
        }
    }

    impl IoStream for UnixTlsStream {
        fn set_read_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
            self.io_box.stream.set_read_timeout(timeout)
        }
        fn set_write_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
            self.io_box.stream.set_write_timeout(timeout)
        }
    }

    impl Drop for UnixTlsStream {
        fn drop(&mut self) {
            unsafe {
                (self.st.api.ssl_free)(self.ssl);
                (self.st.api.ssl_ctx_free)(self.ctx);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_local_and_public_scanner_hosts() {
        assert!(is_local_scanner_host("127.0.0.1"));
        assert!(is_local_scanner_host("192.168.1.42"));
        assert!(is_local_scanner_host("10.0.0.8"));
        assert!(is_local_scanner_host("172.16.5.2"));
        assert!(is_local_scanner_host("169.254.10.20"));
        assert!(is_local_scanner_host("::1"));
        assert!(is_local_scanner_host("[fe80::1]"));
        assert!(is_local_scanner_host("fd00::1234"));
        assert!(is_local_scanner_host("localhost"));
        assert!(is_local_scanner_host("epson-et2850.local"));
        assert!(is_local_scanner_host("scanner-office"));

        assert!(!is_local_scanner_host("example.com"));
        assert!(!is_local_scanner_host("8.8.8.8"));
        assert!(!is_local_scanner_host("github.com"));
    }
}
