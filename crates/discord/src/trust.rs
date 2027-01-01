//! Whom RustCord's connections believe: the public certificate authorities it
//! comes with (Mozilla's list), and those this PC trusts besides, as every
//! browser does. An antivirus, a VPN or a company's proxy that looks into
//! encrypted traffic adds one of its own to the system's list. Without it
//! nothing loaded on such a PC: "CERTIFICATE_VERIFY_FAILED" (#641).

use rustls::pki_types::CertificateDer;
use std::collections::HashSet;
use std::sync::OnceLock;

/// The certificates this PC trusts that aren't on the public list. Read from
/// the system once.
pub fn local() -> &'static [CertificateDer<'static>] {
    static LOCAL: OnceLock<Vec<CertificateDer<'static>>> = OnceLock::new();
    LOCAL.get_or_init(|| {
        let began = std::time::Instant::now();
        // Without knowing what to leave out, nothing is added.
        let own = match system() {
            Ok((roots, excluded)) => besides_public(roots, &excluded),
            Err(e) => {
                log::warn!("certificates: none of this PC's own are trusted: {e}");
                Vec::new()
            }
        };
        log::info!("certificates: {} of this PC's own are trusted too ({} ms)", own.len(), began.elapsed().as_millis());
        own
    })
}

type Certs = Vec<CertificateDer<'static>>;

/// The roots this PC trusts, and those among them not to take. Windows' ROOT
/// also holds Microsoft's public list (AuthRoot), with authorities browsers
/// have since thrown out: only what was added here counts. Read from the
/// stores themselves, which SSL_CERT_FILE and SSL_CERT_DIR can't add to.
#[cfg(windows)]
fn system() -> std::io::Result<(Certs, Certs)> {
    use schannel::cert_context::{CertContext, ValidUses};
    use schannel::cert_store::CertStoreBuilder;
    let mut open = CertStoreBuilder::new();
    open.read_only();
    let der = |c: CertContext| CertificateDer::from(c.to_der().to_vec());
    let mut excluded = Vec::new();
    for name in ["AuthRoot", "Disallowed"] {
        excluded.extend(open.open_current_user(name)?.certs().map(der));
        excluded.extend(open.open_local_machine(name)?.certs().map(der));
    }
    let for_servers = |c: &CertContext| match c.valid_uses() {
        Ok(ValidUses::All) => true,
        Ok(ValidUses::Oids(oids)) => oids.iter().any(|o| o == "1.3.6.1.5.5.7.3.1"),
        Err(_) => false,
    };
    // (The user's ROOT shows the machine's too.)
    let roots = open.open_current_user("ROOT")?.certs().filter(|c| for_servers(c) && c.is_time_valid().unwrap_or(false)).map(der).collect();
    Ok((roots, excluded))
}

#[cfg(not(windows))]
fn system() -> std::io::Result<(Certs, Certs)> {
    // shortcut: with either variable set the library reads only what it names,
    // so nothing is added; read the system's files directly if someone needs both.
    if ["SSL_CERT_FILE", "SSL_CERT_DIR"].iter().any(|v| std::env::var_os(v).is_some()) {
        return Err(std::io::Error::other("SSL_CERT_FILE or SSL_CERT_DIR is set"));
    }
    let system = rustls_native_certs::load_native_certs();
    for error in &system.errors {
        log::info!("certificates: {error}");
    }
    Ok((system.certs, Vec::new()))
}

/// Those of `system` that neither the public list nor `excluded` has, and that
/// can be read (a client refuses to be made with one that can't).
fn besides_public(system: Certs, excluded: &[CertificateDer<'static>]) -> Certs {
    let mut seen: HashSet<Vec<u8>> = webpki_root_certs::TLS_SERVER_ROOT_CERTS.iter().chain(excluded).map(|c| c.to_vec()).collect();
    let mut trial = rustls::RootCertStore::empty();
    system.into_iter().filter(|c| seen.insert(c.to_vec()) && trial.add(c.clone()).is_ok()).collect()
}

/// A client for everything that isn't Discord's API: to be told the rest.
pub fn client() -> reqwest::ClientBuilder {
    local().iter().filter_map(|c| reqwest::Certificate::from_der(c).ok()).fold(reqwest::Client::builder(), |b, c| b.add_root_certificate(c))
}

/// One file or page, asked for on a connection of its own.
pub async fn get(url: &str) -> reqwest::Result<reqwest::Response> {
    client().build()?.get(url).send().await
}

/// The same for the browser-like client; none if the public list will do.
pub(crate) fn store() -> Option<wreq::tls::trust::CertStore> {
    static STORE: OnceLock<Option<wreq::tls::trust::CertStore>> = OnceLock::new();
    let own = || {
        let own = local();
        let all = webpki_root_certs::TLS_SERVER_ROOT_CERTS.iter().chain(own).map(|c| c.as_ref());
        (!own.is_empty()).then(|| wreq::tls::trust::CertStore::from_der_certs(all).ok()).flatten()
    };
    STORE.get_or_init(own).clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_the_public_list_lacks_is_added() {
        let public = webpki_root_certs::TLS_SERVER_ROOT_CERTS;
        let mut system: Vec<CertificateDer<'static>> = public.iter().take(3).cloned().collect();
        assert!(besides_public(system.clone(), &[]).is_empty());
        // (One that is no certificate would keep every client from being made.)
        system.push(CertificateDer::from(vec![1, 2, 3]));
        assert!(besides_public(system, &[]).is_empty());
    }

    #[test]
    fn an_excluded_root_is_not_added() {
        // (A real root, made unlike the public list's by changing its signature.)
        let local = |i: usize| {
            let mut der = webpki_root_certs::TLS_SERVER_ROOT_CERTS[i].to_vec();
            *der.last_mut().unwrap() ^= 1;
            CertificateDer::from(der)
        };
        assert_eq!(besides_public(vec![local(0), local(1)], &[local(0)]), [local(1)]);
    }

    #[test]
    fn clients_can_be_made_with_this_pc_s_own() {
        assert!(client().build().is_ok());
        let mut builder = wreq::Client::builder();
        if let Some(store) = store() {
            builder = builder.tls_cert_store(store);
        }
        assert!(builder.build().is_ok());
    }
}
