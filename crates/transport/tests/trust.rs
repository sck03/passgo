#![allow(clippy::unwrap_used)]
use passgo_transport::tls;

#[tokio::test]
async fn all_trust_entry_points_enforce_the_same_bounds_and_pem_objects() {
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let pem = cert.cert.pem();
    let mut cases = vec![
        Vec::new(),
        b" \n".to_vec(),
        format!("{pem}garbage").into_bytes(),
        format!("{pem}{}", cert.signing_key.serialize_pem()).into_bytes(),
        pem.repeat(tls::MAX_TRUST_CERTIFICATES + 1).into_bytes(),
        vec![b' '; tls::MAX_TRUST_BYTES + 1],
    ];
    let mut oversize = pem.as_bytes().to_vec();
    oversize.resize(tls::MAX_TRUST_BYTES + 1, b' ');
    cases.push(oversize);
    for bytes in cases {
        assert!(tls::client(Some(&bytes), b"h2").is_err());
        assert!(tls::client(Some(&bytes), b"h3").is_err());
        assert!(tls::import_certificate(&bytes).is_err());
    }
    for bytes in [pem.as_bytes(), cert.cert.der().as_ref()] {
        assert!(tls::client(Some(bytes), b"h2").is_ok());
        let imported = tls::import_certificate(bytes).unwrap();
        assert!(imported.len() <= tls::MAX_TRUST_BYTES);
        assert!(tls::client(Some(&imported), b"h3").is_ok());
    }
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.local/tests");
    std::fs::create_dir_all(&root).unwrap();
    let file = root.join(format!("trust-limit-{}.pem", std::process::id()));
    std::fs::write(&file, vec![b' '; tls::MAX_TRUST_BYTES + 1]).unwrap();
    assert!(tls::load_ca(&file).is_err());
    assert!(tls::load_ca_async(&file).await.is_err());
    std::fs::write(&file, pem).unwrap();
    assert_eq!(
        tls::load_ca(&file).unwrap(),
        tls::load_ca_async(&file).await.unwrap()
    );
    std::fs::remove_file(file).unwrap();
}
