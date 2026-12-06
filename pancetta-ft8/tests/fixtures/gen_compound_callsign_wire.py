#!/usr/bin/env python3
"""WSJT-X packjt77 type 1/4 vectors, revision 6b6d74cad872b59f7e1b01ab4ed655bfa420a394.

The committed TSV includes these payloads plus related reports. This calculation
uses only the published wire field widths, not the Rust encoder.
"""
CHARS = ' 0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ/'
NTOKENS = 2063592
MAX22 = 4194304

def hash22(call):
    n = 0
    for ch in call.upper().ljust(11):
        n = n * 38 + CHARS.index(ch)
    return ((47055833459 * n) & ((1 << 64)-1)) >> 42

def basecall(call):
    c = (' ' + call if call[1].isdigit() else call).ljust(6)
    a = [' 0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ', '0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ', '0123456789', ' ABCDEFGHIJKLMNOPQRSTUVWXYZ']
    n = a[0].index(c[0])
    for ch, alphabet in zip(c[1:], [a[1], a[2], a[3], a[3], a[3]]):
        n = n * len(alphabet) + alphabet.index(ch)
    return NTOKENS + MAX22 + n

def payload(bits):
    return int(bits + '000', 2).to_bytes(10, 'big').hex()

def type1(to, sender, extra):
    a = NTOKENS + hash22(to.strip('<>')) if to.startswith('<') else basecall(to)
    b = NTOKENS + hash22(sender.strip('<>')) if sender.startswith('<') else basecall(sender)
    ir = 0
    if extra.startswith('R') and extra != 'RR73':
        ir, extra = 1, extra[1:]
    if extra in ('RRR', 'RR73', '73'):
        grid = 32400 + {'RRR': 2, 'RR73': 3, '73': 4}[extra]
    elif len(extra) == 4 and extra[:2].isalpha():
        grid = ((ord(extra[0])-65)*18 + ord(extra[1])-65)*100 + int(extra[2:])
    elif extra:
        db = int(extra)
        if db < -30: db += 101
        grid = 32400 + 35 + db
    else:
        grid = 32401
    return payload(f'{a:028b}0{b:028b}0{ir:01b}{grid:015b}001')

def type4(exact, hashed, report='', flip=0, cq=0):
    n = 0
    for ch in exact.upper(): n = n*38 + CHARS.index(ch)
    nr = {'': 0, 'RRR': 1, 'RR73': 2, '73': 3}[report]
    return payload(f'{hash22(hashed)>>10 if not cq else 0:012b}{n:058b}{flip:01b}{nr:02b}{cq:01b}100')

if __name__ == '__main__':
    print('text\ti3\tpayload')
    rows = [
        ('CQ VP2V/WE9G', 4, type4('VP2V/WE9G', '', cq=1)),
    ]
    for extra in ['EM10', '', '-10']:
        text = f'<VP2V/WE9G> W5AU' + (f' {extra}' if extra else '')
        rows.append((text, 1, type1('<VP2V/WE9G>', 'W5AU', extra)))
    rows.append(('W5AU <VP2V/WE9G> -10', 1, type1('W5AU', '<VP2V/WE9G>', '-10')))
    rows.append(('<VP2V/WE9G> W5AU R-10', 1, type1('<VP2V/WE9G>', 'W5AU', 'R-10')))
    rows.append(('<W5AU> VP2V/WE9G RR73', 4, type4('VP2V/WE9G', 'W5AU', 'RR73', 0)))
    for report in ['RRR', 'RR73', '73']:
        rows.append((f'VP2V/WE9G <W5AU> {report}', 4, type4('VP2V/WE9G', 'W5AU', report, 1)))
    for extra in ['RR73', '+50', 'R-50', 'R-31']:
        rows.append((f'<VP2V/WE9G> W5AU {extra}', 1, type1('<VP2V/WE9G>', 'W5AU', extra)))
    for text, i3, packed in rows:
        print(f'{text}\t{i3}\t{packed}')
