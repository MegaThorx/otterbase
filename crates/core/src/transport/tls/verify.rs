//! Checks what a server shows, as strictly as the settings ask for.

use std::{net::IpAddr, sync::Arc};

use aws_lc_rs::digest;
use rustls::{
    CertificateError, DigitallySignedStruct, Error, OtherError, SignatureScheme,
    client::{
        WebPkiServerVerifier,
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    },
    crypto::{CryptoProvider, WebPkiSupportedAlgorithms, verify_tls13_signature_with_raw_key},
    pki_types::{CertificateDer, ServerName, SubjectPublicKeyInfoDer, UnixTime},
};
use x509_parser::{
    certificate::X509Certificate,
    extensions::GeneralName,
    oid_registry as oid,
    prelude::{FromDer as _, X509Version},
};

use super::{Trust, files};
use crate::ConnectError;

#[derive(Debug)]
pub struct Verifier {
    algorithms: WebPkiSupportedAlgorithms,
    /// `None` accepts any certificate.
    check: Option<Check>,
}

#[derive(Debug)]
struct Check {
    /// `None` if none of the certificates can be an authority.
    chain: Option<Arc<WebPkiServerVerifier>>,
    trusted: Vec<CertificateDer<'static>>,
    name: bool,
}

impl Verifier {
    pub fn new(trust: Trust, provider: Arc<CryptoProvider>) -> Result<Self, ConnectError> {
        let algorithms = provider.signature_verification_algorithms;
        let check = match trust {
            Trust::Anyone => None,
            Trust::Authorities {
                roots,
                certificates,
                crl_file,
                name,
            } => {
                let revoked = match &crl_file {
                    Some(file) => files::revocations(file)?,
                    None => Vec::new(),
                };
                let chain = match roots.is_empty() {
                    true => None,
                    false => Some(
                        WebPkiServerVerifier::builder_with_provider(roots.into(), provider)
                            .with_crls(revoked)
                            .build()
                            .map_err(|error| {
                                ConnectError::invalid(format!(
                                    "The trusted certificates can't be used: {error}."
                                ))
                            })?,
                    ),
                };
                Some(Check {
                    chain,
                    trusted: certificates,
                    name,
                })
            }
        };
        Ok(Self { algorithms, check })
    }
}

impl Check {
    fn run(
        &self,
        shown: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        name: &ServerName<'_>,
        now: UnixTime,
    ) -> Result<(), Error> {
        let (_, certificate) = X509Certificate::from_der(shown).map_err(|_| bad_encoding())?;
        // Many servers have a certificate they signed themselves, and users
        // name just that one as trusted.
        if self.trusted.iter().any(|trusted| trusted == shown) {
            let now = i64::try_from(now.as_secs()).unwrap_or(i64::MAX);
            if now > certificate.validity().not_after.timestamp() {
                return Err(CertificateError::Expired.into());
            }
            if now < certificate.validity().not_before.timestamp() {
                return Err(CertificateError::NotValidYet.into());
            }
        } else {
            let chain = self.chain.as_ref().ok_or(CertificateError::UnknownIssuer)?;
            match chain.verify_server_cert(shown, intermediates, name, &[], now) {
                // The name is looked at last, and by our own rules below.
                Ok(_)
                | Err(Error::InvalidCertificate(
                    CertificateError::NotValidForName
                    | CertificateError::NotValidForNameContext { .. },
                )) => {}
                Err(_) if certificate.version() != X509Version::V3 => {
                    return Err(Error::InvalidCertificate(CertificateError::Other(
                        OtherError(Arc::new(OldCertificate)),
                    )));
                }
                Err(error) => return Err(error),
            }
        }
        if self.name && !is_for(&certificate, name) {
            return Err(CertificateError::NotValidForNameContext {
                expected: name.to_owned(),
                presented: names(&certificate),
            }
            .into());
        }
        Ok(())
    }
}

#[derive(Debug)]
struct OldCertificate;

impl std::fmt::Display for OldCertificate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("it is in an outdated format, X.509 before version 3")
    }
}

impl std::error::Error for OldCertificate {}

fn bad_encoding() -> Error {
    CertificateError::BadEncoding.into()
}

/// Compares names as `libpq` does: the common name only counts if the
/// certificate lists no alternative names.
fn is_for(certificate: &X509Certificate<'_>, name: &ServerName<'_>) -> bool {
    let alternatives = alternatives(certificate);
    match name {
        ServerName::IpAddress(address) => {
            let address = IpAddr::from(*address);
            let mut listed = false;
            for alternative in alternatives {
                match alternative {
                    GeneralName::IPAddress(bytes) => {
                        listed = true;
                        if parse_address(bytes) == Some(address) {
                            return true;
                        }
                    }
                    GeneralName::DNSName(_) => listed = true,
                    _ => {}
                }
            }
            !listed && common_name(certificate).is_some_and(|cn| cn == address.to_string())
        }
        ServerName::DnsName(host) => {
            let mut listed = alternatives.iter().filter_map(|name| match name {
                GeneralName::DNSName(pattern) => Some(*pattern),
                _ => None,
            });
            match listed.clone().next() {
                Some(_) => listed.any(|pattern| matches_host(pattern, host.as_ref())),
                None => common_name(certificate)
                    .is_some_and(|pattern| matches_host(pattern, host.as_ref())),
            }
        }
        _ => false,
    }
}

/// `*.example.com` stands for exactly one more label.
fn matches_host(pattern: &str, host: &str) -> bool {
    let host = host.trim_end_matches('.');
    if pattern.eq_ignore_ascii_case(host) {
        return true;
    }
    match (pattern.strip_prefix("*."), host.split_once('.')) {
        (Some(pattern), Some((label, rest))) => {
            !label.is_empty() && !pattern.is_empty() && pattern.eq_ignore_ascii_case(rest)
        }
        _ => false,
    }
}

fn parse_address(bytes: &[u8]) -> Option<IpAddr> {
    match bytes.len() {
        4 => <[u8; 4]>::try_from(bytes).ok().map(IpAddr::from),
        16 => <[u8; 16]>::try_from(bytes).ok().map(IpAddr::from),
        _ => None,
    }
}

fn alternatives<'a>(certificate: &'a X509Certificate<'_>) -> Vec<&'a GeneralName<'a>> {
    let extension = certificate.subject_alternative_name().ok().flatten();
    extension.map_or_else(Vec::new, |found| found.value.general_names.iter().collect())
}

fn common_name<'a>(certificate: &'a X509Certificate<'_>) -> Option<&'a str> {
    certificate
        .subject()
        .iter_common_name()
        .next()?
        .as_str()
        .ok()
}

fn names(certificate: &X509Certificate<'_>) -> Vec<String> {
    let listed: Vec<_> = alternatives(certificate)
        .into_iter()
        .filter_map(|name| match name {
            GeneralName::DNSName(name) => Some((*name).to_owned()),
            GeneralName::IPAddress(bytes) => parse_address(bytes).map(|ip| ip.to_string()),
            _ => None,
        })
        .collect();
    match listed.is_empty() {
        true => common_name(certificate)
            .map(str::to_owned)
            .into_iter()
            .collect(),
        false => listed,
    }
}

impl ServerCertVerifier for Verifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        _: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        if let Some(check) = &self.check {
            check.run(end_entity, intermediates, server_name, now)?;
        }
        Ok(ServerCertVerified::assertion())
    }

    // Whoever is at the other end must own the key of the certificate, even if
    // nothing else about it is checked. Both look at the bare key, because the
    // usual way refuses certificates in old formats.

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        let key = public_key(certificate)?;
        let key = webpki::RawPublicKeyEntity::try_from(&key).map_err(|_| bad_encoding())?;
        let mapping = self.algorithms.mapping.iter();
        let fits = mapping
            .filter(|(scheme, _)| *scheme == signed.scheme)
            .flat_map(|(_, algorithms)| algorithms.iter())
            .any(|algorithm| {
                key.verify_signature(*algorithm, message, signed.signature())
                    .is_ok()
            });
        match fits {
            true => Ok(HandshakeSignatureValid::assertion()),
            false => Err(CertificateError::BadSignature.into()),
        }
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        let key = public_key(certificate)?;
        verify_tls13_signature_with_raw_key(message, &key, signed, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

fn public_key(certificate: &CertificateDer<'_>) -> Result<SubjectPublicKeyInfoDer<'static>, Error> {
    let (_, certificate) = X509Certificate::from_der(certificate).map_err(|_| bad_encoding())?;
    Ok(SubjectPublicKeyInfoDer::from(
        certificate.public_key().raw.to_vec(),
    ))
}

/// The hash of the certificate that RFC 5929 calls `tls-server-end-point`.
/// Nothing is defined for signatures without a hash of their own.
pub fn binding(certificate: &CertificateDer<'_>) -> Option<Vec<u8>> {
    let (_, parsed) = X509Certificate::from_der(certificate).ok()?;
    let signature = &parsed.signature_algorithm.algorithm;
    let sha256 = [
        oid::OID_PKCS1_MD5WITHRSAENC,
        oid::OID_PKCS1_SHA1WITHRSA,
        oid::OID_PKCS1_SHA256WITHRSA,
        oid::OID_SIG_ECDSA_WITH_SHA256,
    ];
    let algorithm = if sha256.contains(signature) {
        &digest::SHA256
    } else if [oid::OID_PKCS1_SHA384WITHRSA, oid::OID_SIG_ECDSA_WITH_SHA384].contains(signature) {
        &digest::SHA384
    } else if [oid::OID_PKCS1_SHA512WITHRSA, oid::OID_SIG_ECDSA_WITH_SHA512].contains(signature) {
        &digest::SHA512
    } else {
        return None;
    };
    Some(digest::digest(algorithm, certificate).as_ref().to_vec())
}

#[cfg(test)]
mod tests {
    use super::matches_host;

    #[test]
    fn wildcards_stand_for_one_label() {
        assert!(matches_host("db.example.com", "DB.example.com"));
        assert!(matches_host("*.example.com", "db.example.com"));
        for host in [
            "example.com",
            "a.b.example.com",
            ".example.com",
            "db.example.org",
        ] {
            assert!(!matches_host("*.example.com", host), "{host}");
        }
        assert!(!matches_host("*", "db"));
        assert!(!matches_host("d*.example.com", "db.example.com"));
    }
}
