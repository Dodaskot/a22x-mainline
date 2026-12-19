//! Test-only synthetic workload. Includes the generated XML in process RSS.
use ims_dialplan::DialPlan;
use std::fmt::Write;
use std::hint::black_box;
use std::time::Instant;

fn main() {
    let mut xml = String::with_capacity(2 * 1024 * 1024);
    xml.push_str("<serviceproviders><country code='us'>");
    for i in 0..60_000 {
        write!(xml, "<network-id mcc='001' mnc='{:03}'/>", i % 1000).unwrap();
    }
    xml.push_str("</country></serviceproviders>");
    let begin = Instant::now();
    let plan = DialPlan::from_xml(Some(xml.as_bytes()), None);
    let load = begin.elapsed();
    assert_eq!(plan.regions_by_plmn().count(), 1000);

    let begin = Instant::now();
    for _ in 0..100_000 {
        let imsi = black_box("001010");
        assert_eq!(black_box(plan.home_plmn(imsi)), Some("001010"));
        assert_eq!(black_box(plan.home_region(imsi)), Some("US"));
        assert!(black_box(plan.full_number(black_box("+12025550123"), imsi)).is_some());
    }
    let lookups = begin.elapsed();
    // SAFETY: getrusage writes a complete libc::rusage object on success.
    let stats = unsafe {
        let mut stats = std::mem::MaybeUninit::uninit();
        assert_eq!(libc::getrusage(libc::RUSAGE_SELF, stats.as_mut_ptr()), 0);
        stats.assume_init()
    };
    println!(
        "xml_bytes={} rows=60000 unique=1000 parse_us={} lookup_sets=100000 lookup_us={} max_rss_kib={} user_cpu_us={} sys_cpu_us={}",
        xml.len(),
        load.as_micros(),
        lookups.as_micros(),
        stats.ru_maxrss,
        stats.ru_utime.tv_sec * 1_000_000 + stats.ru_utime.tv_usec,
        stats.ru_stime.tv_sec * 1_000_000 + stats.ru_stime.tv_usec,
    );
}
