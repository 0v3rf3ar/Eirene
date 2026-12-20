use std::fs;
use std::io;
use std::net::Ipv4Addr;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt};

fn tls_directory() -> io::Result<std::path::PathBuf> {
    let directory = crate::sessions::data_dir()?.join("tls");
    #[cfg(unix)]
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&directory)?;
    #[cfg(windows)]
    std::fs::create_dir_all(&directory)?;
    let metadata = fs::symlink_metadata(&directory)?;
    #[cfg(unix)]
    if !metadata.is_dir()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o077 != 0
    {
        return Err(io::Error::other(
            "The tls directory must be private and owned by this user",
        ));
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if !metadata.is_dir() || metadata.file_attributes() & 0x400 != 0 {
            return Err(io::Error::other("invalid TLS directory"));
        }
    }
    Ok(directory)
}

pub fn local_files(
    address: Ipv4Addr,
) -> io::Result<(std::path::PathBuf, std::path::PathBuf, std::path::PathBuf)> {
    use openssl::{
        asn1::Asn1Time,
        bn::{BigNum, MsbOption},
        hash::MessageDigest,
        nid::Nid,
        pkey::PKey,
        rsa::Rsa,
        x509::{
            X509, X509NameBuilder,
            extension::{
                AuthorityKeyIdentifier, BasicConstraints, ExtendedKeyUsage, KeyUsage,
                SubjectAlternativeName, SubjectKeyIdentifier,
            },
        },
    };
    let directory = tls_directory()?;
    let lock = crate::storage::private_file()
        .create(true)
        .open(directory.join("local.lock"))?;
    lock.try_lock().map_err(io::Error::other)?;
    let ca = directory.join("local-ca.crt");
    let ca_key = directory.join("local-ca.key");
    let cert = directory.join(format!("local-{address}.crt"));
    let key = directory.join(format!("local-{address}.key"));
    let serial = || -> Result<_, openssl::error::ErrorStack> {
        let mut serial = BigNum::new()?;
        serial.rand(128, MsbOption::ONE, false)?;
        serial.to_asn1_integer()
    };
    let (issuer, issuer_key) = match (fs::read(&ca), fs::read(&ca_key)) {
        (Ok(certificate), Ok(private_key)) => (
            X509::from_pem(&certificate)?,
            PKey::private_key_from_pem(&private_key)?,
        ),
        (Err(cert_error), Err(key_error))
            if cert_error.kind() == io::ErrorKind::NotFound
                && key_error.kind() == io::ErrorKind::NotFound =>
        {
            let private_key = PKey::from_rsa(Rsa::generate(3072)?)?;
            let mut name = X509NameBuilder::new()?;
            name.append_entry_by_nid(Nid::COMMONNAME, "eirene Local Remote Control")?;
            let name = name.build();
            let mut ca_builder = X509::builder()?;
            ca_builder.set_version(2)?;
            ca_builder.set_serial_number(&*serial()?)?;
            ca_builder.set_subject_name(&name)?;
            ca_builder.set_issuer_name(&name)?;
            ca_builder.set_pubkey(&private_key)?;
            ca_builder.set_not_before(&*Asn1Time::days_from_now(0)?)?;
            ca_builder.set_not_after(&*Asn1Time::days_from_now(3650)?)?;
            ca_builder
                .append_extension(BasicConstraints::new().critical().ca().pathlen(0).build()?)?;
            ca_builder.append_extension(
                KeyUsage::new()
                    .critical()
                    .key_cert_sign()
                    .crl_sign()
                    .build()?,
            )?;
            let subject_key =
                SubjectKeyIdentifier::new().build(&ca_builder.x509v3_context(None, None))?;
            ca_builder.append_extension(subject_key)?;
            ca_builder.sign(&private_key, MessageDigest::sha256())?;
            let certificate = ca_builder.build();
            crate::storage::replace(&ca_key, &private_key.private_key_to_pem_pkcs8()?, || Ok(()))?;
            crate::storage::replace(&ca, &certificate.to_pem()?, || Ok(()))?;
            (certificate, private_key)
        }
        (Err(error), _) | (_, Err(error)) => return Err(error),
    };

    let private_key = PKey::from_rsa(Rsa::generate(2048)?)?;
    let mut name = X509NameBuilder::new()?;
    name.append_entry_by_nid(Nid::COMMONNAME, &address.to_string())?;
    let mut leaf = X509::builder()?;
    leaf.set_version(2)?;
    leaf.set_serial_number(&*serial()?)?;
    leaf.set_subject_name(&name.build())?;
    leaf.set_issuer_name(issuer.subject_name())?;
    leaf.set_pubkey(&private_key)?;
    leaf.set_not_before(&*Asn1Time::days_from_now(0)?)?;
    leaf.set_not_after(&*Asn1Time::days_from_now(30)?)?;
    leaf.append_extension(BasicConstraints::new().critical().build()?)?;
    leaf.append_extension(
        KeyUsage::new()
            .critical()
            .digital_signature()
            .key_encipherment()
            .build()?,
    )?;
    leaf.append_extension(ExtendedKeyUsage::new().server_auth().build()?)?;
    let alternative_name = SubjectAlternativeName::new()
        .ip(&address.to_string())
        .build(&leaf.x509v3_context(Some(&issuer), None))?;
    leaf.append_extension(alternative_name)?;
    let subject_key =
        SubjectKeyIdentifier::new().build(&leaf.x509v3_context(Some(&issuer), None))?;
    let authority_key = AuthorityKeyIdentifier::new()
        .keyid(true)
        .build(&leaf.x509v3_context(Some(&issuer), None))?;
    leaf.append_extension(subject_key)?;
    leaf.append_extension(authority_key)?;
    leaf.sign(&issuer_key, MessageDigest::sha256())?;
    crate::storage::replace(&key, &private_key.private_key_to_pem_pkcs8()?, || Ok(()))?;
    crate::storage::replace(&cert, &leaf.build().to_pem()?, || Ok(()))?;
    Ok((cert, key, ca))
}
