// SPDX-License-Identifier: GPL-2.0-or-later
//! Public build facts from the verified R1 userspace reference,
//! SHA-256 5be9a8e15fad8f447cd9ccb3474737f63f754ab4f06b03ac3d0c75745a836a8c.
//! No fallback profile or runtime override.
pub const BASE: &str = "/run/a22x/conn";
pub(crate) const MUX: &str = "/run/a22x/conn/kernels";
pub(crate) const RELEASE: &str = "7.2.0-a22x-camid-r1-e4bt";
pub const WMT: &str = "/run/a22x/conn/a22x-wmt";
pub(crate) const NAMES: [&str; 5] = [
    "btif",
    "wmt_drv",
    "wmt_chrdev_wifi",
    "wlan_6833_axi",
    "btmtk_stp",
];

#[derive(Clone, Copy)]
pub(crate) struct FileFact {
    pub size: usize,
    pub digest: [u8; 32],
}

#[derive(Clone, Copy)]
pub(crate) struct Item {
    pub file: FileFact,
    pub note: [u8; 32],
}

#[derive(Clone, Copy)]
pub(crate) struct Facts {
    pub tool: FileFact,
    pub items: [Item; 5],
}

const fn hex<const N: usize>(s: &str) -> [u8; N] {
    const fn digit(x: u8) -> u8 {
        match x {
            b'0'..=b'9' => x - b'0',
            b'a'..=b'f' => x - b'a' + 10,
            _ => panic!("invalid public digest"),
        }
    }
    let bytes = s.as_bytes();
    assert!(bytes.len() == N * 2);
    let mut result = [0; N];
    let mut i = 0;
    while i < N {
        result[i] = digit(bytes[2 * i]) * 16 + digit(bytes[2 * i + 1]);
        i += 1;
    }
    result
}

const fn file(size: usize, digest: &str) -> FileFact {
    FileFact {
        size,
        digest: hex(digest),
    }
}

pub(crate) const CURRENT: Facts = Facts {
    tool: file(
        597904,
        "0c42fdd0c7ef554e5ab6002fd859ddaaf3bc9e6679e2a9ccf1df922eca8ceb1d",
    ),
    items: [
        Item {
            file: file(
                183696,
                "a5099e29bb02735d47da53035f9753baaf85328e840be10d422c70224ac7b76e",
            ),
            note: hex("0d326c8295867b33021193ab75733da738af7b7edace06c5b8da3f90cacae23b"),
        },
        Item {
            file: file(
                1692832,
                "338f0f1c5ff0c95ed068794556235cf01c37a90539cb9f63e791f0ab0ab15d69",
            ),
            note: hex("48e1bec55cfafc891b057ad3873ddc4e74ca8afcfc0193d7de32ce2192d906b4"),
        },
        Item {
            file: file(
                68704,
                "7a574e69622f0fcb95e7b9ba5f1f2e3b8b6586d3d894c5c2f9ef02fd97a26dbb",
            ),
            note: hex("e519049d2f866081c97e810708f2654a6d04917a003d39eae87b520d184d8355"),
        },
        Item {
            file: file(
                7231816,
                "0fc5677663855f3db4750bb2f97dafc52750216e00b69f124e07d11d5cad110b",
            ),
            note: hex("30be6141589f99fdda419d874826562f93c737588856293889ecb0905667ff85"),
        },
        Item {
            file: file(
                21248,
                "38a0a676abcbbad28fcd1b2c64e96186c1b163177e349f1eb0dfa4fa70779004",
            ),
            note: hex("29580b1f16ca3c7ff80a73765045d93d0020f602c5c9f4b2145e47e6aad6cd7a"),
        },
    ],
};
