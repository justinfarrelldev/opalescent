"""Bounded frame reads for the external database loopback probes."""


def read_exact(peer, size):
    data = bytearray()
    while len(data) < size:
        part = peer.recv(size - len(data))
        assert part, f'premature EOF after {len(data)} of {size} bytes'
        data.extend(part)
    return bytes(data)


def receive_frame(peer):
    size = int.from_bytes(read_exact(peer, 4), 'big')
    assert 0 < size <= 65536, size
    return read_exact(peer, size).decode()
