use super::*;

#[test]
fn normalizes_years_only_at_word_boundaries() {
    assert_eq!(
        family("CN=Caddy 2025 - 23450 Yr2025 2000_y x;2026"),
        "CN=Caddy YYYY - 23450 Yr2025 2000_y x;YYYY"
    );
}

#[test]
#[ignore = "requires the TypeScript client's public certificate fixtures"]
fn inventory_uses_exact_der_and_counts_other_roots_once() {
    let root = std::env::var_os("HACK_CLI_REFERENCE_ROOT").unwrap();
    let fixtures =
        fs::read_to_string(Path::new(&root).join("tests/helpers/ca-certificates.ts")).unwrap();
    let pem = |name: &str| {
        fixtures
            .split_once(&format!("export const {name}_PEM = `"))
            .unwrap()
            .1
            .split_once('`')
            .unwrap()
            .0
    };
    let current = pem("CURRENT_CA").as_bytes();
    let now = certificates(current)
        .next()
        .unwrap()
        .1
        .tbs_certificate
        .validity
        .not_before
        .to_unix_duration()
        + Duration::from_secs(1);
    let list = [
        "OLD_CA",
        "OLD_CA",
        "EXPIRED_SAME_SUBJECT_CA",
        "NOT_YET_VALID_SAME_SUBJECT_CA",
        "UNRELATED_CA",
        "NON_CA_LEAF",
        "INTERMEDIATE_CA",
    ]
    .map(pem)
    .join("\n");
    let (present, info) = inventory(current, list.as_bytes(), now).unwrap();
    assert!(!present);
    assert_eq!((info.count, info.expired, info.not_yet_valid), (3, 1, 1));
    assert!(info.sha256.windows(2).all(|p| p[0] < p[1]));
    let (present, matched) = inventory(
        current,
        format!("{list}\n{}", pem("CURRENT_CA")).as_bytes(),
        now,
    )
    .unwrap();
    assert!(present);
    assert_eq!(info.sha256, matched.sha256);
    let (present, dated) = inventory(
        pem("CADDY_2026_ROOT").as_bytes(),
        pem("CADDY_2025_ROOT").as_bytes(),
        now,
    )
    .unwrap();
    assert!(!present);
    assert_eq!(dated.count, 1);
}
