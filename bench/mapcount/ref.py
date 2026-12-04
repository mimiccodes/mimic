# mapcount: the reference (a dict). See main.mim.
M = (1 << 64) - 1


def mix(v):
    x1 = ((v + 1) * 0x9E3779B97F4A7C15) & M
    x2 = ((x1 ^ (x1 >> 30)) * 0xBF58476D1CE4E5B9) & M
    x3 = ((x2 ^ (x2 >> 27)) * 0x94D049BB133111EB) & M
    return (x3 ^ (x3 >> 31)) >> 1


m = {}
for i in range(2000000):
    k = mix(i) % 200003
    m[k] = m.get(k, 0) + i % 7 + 1
found = got = 0
for q in range(1000000):
    k = q * 7 % 400000
    if k in m:
        found += 1
        got += m[k]
print(f"{len(m)} {sum(m.values())} {found} {got}")
