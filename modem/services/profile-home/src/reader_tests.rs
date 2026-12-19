use super::{verified_read, Error};

#[derive(Default)]
struct Fixture {
    closed: bool,
    checks: usize,
    reads: usize,
}

#[test]
fn only_two_matching_roots_release_the_record() {
    for fail_at in [0, 1, 2, 3] {
        let mut f = Fixture::default();
        let mut dst = [0xaa; 16];
        let result = verified_read(
            &mut f,
            &mut dst,
            |s| s.closed,
            |s| {
                s.checks += 1;
                if fail_at == s.checks {
                    s.closed = true;
                    return Err(Error::Stale);
                }
                Ok(())
            },
            |s, buf| {
                s.reads += 1;
                buf[..4].copy_from_slice(b"test");
                if fail_at == 3 {
                    s.closed = true;
                    return Err(Error::Unavailable);
                }
                buf[4..].fill(0);
                Ok(4)
            },
        );
        assert_eq!(f.checks, if matches!(fail_at, 1 | 3) { 1 } else { 2 });
        assert_eq!(f.reads, usize::from(fail_at != 1));
        if fail_at == 0 {
            assert_eq!(result, Ok(4));
            assert_eq!(&dst[..4], b"test");
            assert_eq!(&dst[4..], &[0; 12]);
            continue;
        }
        assert_eq!(
            result,
            Err(if fail_at == 3 {
                Error::Unavailable
            } else {
                Error::Stale
            })
        );
        assert_eq!(dst, [0; 16]);
        dst.fill(0xcc);
        assert_eq!(
            verified_read(
                &mut f,
                &mut dst,
                |s| s.closed,
                |_| panic!("root requested after terminal close"),
                |_, _| panic!("read after terminal close"),
            ),
            Err(Error::Stale)
        );
        assert_eq!(dst, [0; 16]);
    }
}
