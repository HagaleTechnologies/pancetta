# Hashed callsign retention (PAN-610)

FT8 sends some callsigns as hashes: 12 bits in an i3=4 nonstandard-callsign
frame, 22 bits in a standard field, and 10 bits as the DXpedition Fox
signature. The decoder turns a hash back into text only from callsigns it has
already heard in plain text. Before PAN-610 its table kept every callsign it
ever decoded, and the first time two different callsigns landed in one bucket
the bucket stayed unresolved for the life of the process (PAN-26, PAN-22).
With N other callsigns learned, the station's own 12-bit bucket survived with
probability (4095/4096)^N: 50% at about 2,800 heard callsigns, 9% at 10,000
and under 1% at 20,000. A busy band supplies a few thousand distinct callsigns
a day, so a station left running stopped resolving compound-callsign replies
to its own call within days. Those replies rendered `<...>` and never reached
the QSO. The 1,024-bucket Fox table decayed the same way after about 5,000.

## The bound

The table keeps the 512 most recently learned callsigns
(`pancetta_ft8::message::LEARNED_CALLSIGN_LIMIT`). Recency is a logical
counter stamped on every learn, ordered by most recent decode. It reads no
clock, so tests stay deterministic and slot timing still reads time only
through the coordinator's `SlotClock`. Learning a callsign again moves it to
most recent. When a new callsign would exceed the bound, the least recently
learned one is dropped from every bucket it held. The limit is a constant, not
a configuration key, and applies to FT8, FT4 and FT2, which share the parser.

512 keeps the per-window copy into the reference decoder under half a
millisecond and leaves about 12% of just-heard unpinned callsigns sharing a
12-bit bucket with another retained one. A callsign heard longer ago than 512
distinct callsigns renders `<...>` when it next arrives hashed. On a busy band
that is a few minutes of traffic.

## Ambiguity among retained callsigns

A bucket resolves from learned callsigns only when exactly one retained
callsign hashes to it. Two in-bound callsigns in one bucket stay ambiguous
and render `<...>`, so the PAN-26 rule holds for everything in bound: a bucket
is never relabelled by whichever callsign was learned last. The ambiguity is
derived from the bounded set, not stored, so it ends once one of the two ages
out, and an aged-out callsign frees its bucket.

## Pins

Pinned callsigns win their bucket over learned callsigns. The ranks per table
width are:

- 12-bit and 22-bit: the station callsign first, then the active QSO partners.
- 10-bit: engaged Foxes only. The 10-bit table is read only for Fox
  signatures, so the station callsign and ordinary partners stay out of it and
  cannot relabel a Fox (an own call shares a Fox's 10-bit hash 1 time in
  1,024).

Two different callsigns of the same rank in one bucket stay ambiguous and do
not fall through to learned callsigns: two partners, or two engaged Foxes,
that share a hash render `<...>`.

Pins are replaced per source. The station callsign is pinned once per decoder,
at start, on a rebuild and on a panic rebuild; an empty callsign clears it.
Active partners are pinned every window from the QSO manager's active QSOs,
ordinary and compound callsigns alike, so an ended QSO unpins the next window.
Engaged Foxes are pinned every window from `active_hound_foxes`, so
`set_hound_foxes` replaces the Fox set instead of adding to it. Pinning also
learns the callsign, so pinned callsigns still appear in `learned_callsigns()`
and stay recent while they are re-pinned.

## Rebuild and the reference decoder

`learned_callsigns()` returns the retained callsigns oldest first, at most 512.
Replaying that list through `seed_hash_callsign` on a new decoder reproduces
the same learned set, order and resolution. Pins are not exported; their
sources re-supply them. `rebuild_decoder_pair` replays the reference-only
callsigns first and the native list after them, so the native decoder's most
recent callsigns win when the union exceeds 512, then pins the station
callsign. The per-window reference sync copies at most 512 callsigns.

## Accepted cost

A pinned callsign always wins. An unrelated hashed callsign that shares the
station's 12-bit hash (1 in 4,096) reads as the station callsign. That is the
same relabelling the last writer caused before PAN-26, now confined to the
station and its active partners, where a wrong label is far cheaper than a
reply to us that never resolves.

## Out of scope

Persisting the table across restarts, making the limit configurable, and any
change to the hash function or to how the QSO engine matches `<CALL>` and
`<...>`.
