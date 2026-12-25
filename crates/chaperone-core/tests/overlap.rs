use chaperone_core::overlap::{Changed, shared};

fn changed(path: &str, lines: Option<u64>) -> Changed {
    Changed {
        path: path.into(),
        added: lines,
        removed: lines,
    }
}

#[test]
fn each_pair_on_the_same_files_is_listed_the_heaviest_first() {
    let a = [changed("both", Some(2)), changed("docs", Some(400))];
    let b = [changed("docs", Some(1)), changed("logo", None)];
    let c = [changed("both", Some(30)), changed("logo", None)];
    let d = [changed("alone", Some(9))];
    let pairs = shared(&[&a, &b, &c, &d]);
    let said = |p: &chaperone_core::overlap::Shared| {
        let files = p.files.iter();
        let files = files.map(|(x, y)| format!("{} {x} {y}", x.path));
        (p.lanes, files.collect::<Vec<_>>())
    };
    let said: Vec<_> = pairs.iter().map(said).collect();
    assert_eq!(
        said,
        [
            ((0, 2), vec!["both +2 -2 +30 -30".to_string()]),
            ((0, 1), vec!["docs +400 -400 +1 -1".to_string()]),
            ((1, 2), vec!["logo binary binary".to_string()]),
        ]
    );
}
