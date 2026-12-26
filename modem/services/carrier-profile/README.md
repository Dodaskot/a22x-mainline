# a22x-carrier-profile

The IMS settings of the home operator, as data. `Table::parse` reads one text
file strictly, `Table::select` finds the settings for a card, `Profile` has a
typed field for each setting and a default for an operator nobody described.

## Default

The open Android `CarrierConfigManager` (Apache 2.0) names the 3GPP rule and a
default for most fields; `src/profile.rs` follows it and says where it has no
key. The default is part of the format: a table carries its digest, because a
profile is stored as its differences.

## File

`/etc/a22x/carrier-profiles`, a regular file of the administrator, not writable
by others, at most 256 KiB, or else `/run/a22x/share/a22x/carrier-profiles` of
the release. The format is described in `src/table.rs`.

- No file: the service keeps the settings which it had before there were tables.
- Damaged file, unknown field, value out of bounds, another default: the whole
  file is refused with a reason in the journal, and it is the same as no file.
- Rollback: remove the file. It is read once for each card.
- An empty file of the administrator switches the one of the release off.

## Access points

`access-points` in the same two places is a second table with the same rows,
for mobile data and multimedia messages. Its format is described in `src/apn.rs`. It is
made from open lists of the Android Open Source Project and keeps their Apache
License 2.0, so it may be passed on with that notice:

    tools/convert_apn.py apns-full-conf.xml carrier_list.textpb access-points

It never holds a user or a password. A login which the source names is marked,
so that the journal can say why a network may refuse the service.

## Matching

Every condition of a row has to hold; then IMSI digits are more telling than
GID1, GID1 than GID2 and GID2 than the operator name on the card, as in
Android's open carrier resolver. Of two conditions of the same kind the longer
one counts. Two equal matches with different settings are no match. The code is compared exactly: 00101 and 001001 are two networks.

## Making a table

    cargo run --release --example carrier-table -- defaults >defaults
    tools/convert.py defaults imsprofile.json mnomap.json globalsettings.json carrier-profiles
    cargo run --release --example carrier-table -- check carrier-profiles

`tools/convert.py` reads the settings of the stock firmware of the phone's own
owner. Its output is derived from the vendor's data. It belongs on that phone
and not into this repository; only the code, the default and rows tested by
this project do.

`tools/own.txt` has those rows and `tools/own.py` makes the table of a release
from them. A table only fits the default it was made with: make it again after
a change in `src/profile.rs`.

## What the service follows

It follows a setting once its code can, which `READY` in the service lists, and
the journal names the rest. A profile with `held=on` belongs to a card which
works today with other values. It is only compared, until the administrator
names a setting in `/etc/a22x/carrier-follow`. For all other cards a word there
such as `-integrity` switches a setting off. Without the file nothing is off.
A card without a row has the default profile and is not held.
