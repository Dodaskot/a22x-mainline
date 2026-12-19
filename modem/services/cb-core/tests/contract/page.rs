use super::*;

#[test]
fn frames_padding_languages_and_extensions() {
    assert_eq!(cb_text(0x11, &[1, 2, 0, 65, 0xd8, 0x3d, 0xde, 0]), "A😀");
    assert_eq!(cb_text(0x48, &[0xd8, 0, 4]), "�");
    assert_eq!(cb_text(0x98, &[0, 65, 0, 66]), "AB");
    assert_eq!(cb_text(0x44, &[0]), "@");
    assert_eq!(cb_text(0x10, &[0, 0, 0, 0]), "@");
    let mut raw = frame(0xabcd, 0x0123, 0, "а😀\r@@\n");
    let p = cb_page_parse(&raw).unwrap();
    assert_eq!(
        (p.serial, p.channel, p.number, p.total),
        (0xabcd, 0x0123, 1, 1)
    );
    assert_eq!(p.text, "а😀");
    assert!(cb_page_parse(&raw[..89]).is_none());
    for pp in [1, 0x10, 0x21, 0xfe] {
        raw[7] = pp;
        assert!(cb_page_parse(&raw).is_none());
    }
    raw[7] = 0xff;
    assert_eq!(cb_page_parse(&raw).unwrap().number, 15);
    raw[1] = 87;
    assert!(cb_page_parse(&raw).is_none());
}

#[test]
fn out_of_order_exact_duplicates_and_test_labels() {
    let mut pages = Reassembler::default();
    for n in (1..=15).rev() {
        let data = frame(1, 4380, (n << 4) | 15, &n.to_string());
        let next = pages.push(0, &data);
        assert!(pages.push(0, &[&data[..], b"tail"].concat()).is_none());
        if n > 1 {
            assert!(next.is_none());
        } else {
            assert_eq!(next.unwrap().body, "123456789101112131415");
        }
    }
    for channel in [4380, 4393, 4398, 4399, 4379, 4381, 0, 65535] {
        let msg = pages.push(0, &frame(2, channel, 0, "X\0Y")).unwrap();
        assert_eq!(msg.body, "X�Y");
        assert_eq!(msg.is_test(), matches!(channel, 4380 | 4393 | 4398 | 4399));
        assert_eq!(
            msg.title(),
            if msg.is_test() {
                "Екстрене сповіщення (тест)"
            } else {
                "Екстрене сповіщення"
            }
        );
    }
}

#[test]
fn malformed_clears_all_partial_while_conflict_drops_only_one_key() {
    for (at, value) in [(0, 2), (6, 0x58), (7, 0x13), (89, 1)] {
        let mut pages = Reassembler::default();
        let data = frame(2, 9, 0x12, "A");
        pages.push(0, &data);
        pages.push(0, &frame(1, 9, 0x12, "B"));
        let mut other = data;
        other[at] = value;
        assert!(pages.push(0, &other).is_none());
        assert!(pages.push(0, &frame(2, 9, 0x22, "C")).is_none());
        assert_eq!(pages.push(0, &frame(1, 9, 0x22, "D")).unwrap().body, "BD");
        pages.push(0, &[]);
        assert!(pages.push(0, &data).is_none());
        assert!(pages.push(0, &frame(1, 9, 0x11, "E")).is_none());
    }
}

#[test]
fn age_is_from_first_page_and_completion_not_last_repeat() {
    let mut pages = Reassembler::default();
    let a = frame(1, 2, 0x12, "A");
    let b = frame(1, 2, 0x22, "B");
    let page_ns = 300_000_000_000;
    let seen_ns = 86_400_000_000_000;
    pages.push(0, &a);
    pages.push(page_ns - 1, &a);
    assert!(pages.push(page_ns, &b).is_none());
    assert!(pages.push(page_ns + 1, &a).is_some());
    let c = frame(1, 2, 0x11, "C");
    assert!(pages.push(page_ns + seen_ns, &c).is_none());
    assert!(pages.push(page_ns + seen_ns + 1, &c).is_some());
    assert!(pages.push(0, &c).is_some());
}

#[test]
fn bounded_fifo_does_not_refresh_on_duplicates() {
    let mut pages = Reassembler::default();
    for i in 0..=32 {
        if i == 32 {
            pages.push(1, &frame(0, 0, 0x12, "A"));
        }
        pages.push(1, &frame(i, 0, 0x12, "A"));
    }
    assert!(pages.push(1, &frame(1, 0, 0x22, "B")).is_some());
    assert!(pages.push(1, &frame(0, 0, 0x22, "B")).is_none());
    for i in 0..=256 {
        if i == 256 {
            assert!(pages.push(1, &frame(0, 1, 0, "X")).is_none());
        }
        assert!(pages.push(1, &frame(i, 1, 0, "A")).is_some());
    }
    assert!(pages.push(1, &frame(1, 1, 0, "C")).is_none());
    assert!(pages.push(1, &frame(0, 1, 0, "C")).is_some());
}
