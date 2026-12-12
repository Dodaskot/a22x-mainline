"""Construct SM-A226B SIPC media settings. Insert live addresses and negotiated values at call setup."""
import struct


def channel(remove=False):
    """1601 create/delete. Leave both address buffers empty and the carrier field unresolved."""
    channel = bytearray(45)
    channel[1] = 2 if remove else 1
    if remove:
        channel[2:11] = b'\xff' * 9
        channel[27] = channel[44] = 0xff
    else:
        channel[44] = 1
    return channel.hex() + '<mno>'


def codec(wide):
    """1602 AMR. The call handler replaces payload numbers and mode-set from negotiated SDP."""
    fmt = bytearray(58)
    fmt[1:3] = bytes([0xff, 0x21])
    coding, pt, rate, options, modes = (7, 116, 16000, 16, 7) if wide else (6, 96, 8000, 2, 0x95)
    struct.pack_into('<BBH', fmt, 5, coding, pt, rate)
    fmt[10] = options
    fmt[13:16] = bytes([20, 40, 1])
    fmt[22] = 1
    struct.pack_into('<HB', fmt, 26, modes, pt)
    return fmt.hex()


def rtp_options(incoming):
    """1605. Direction-specific modem options, no key block. RTCP rates may be updated from SDP."""
    data = bytearray(71)
    struct.pack_into('<H', data, 1, 0x208e)
    data[3] = data[47] = 0xff
    struct.pack_into('<II', data, 5, 20, 0 if incoming else 20)
    data[13:16] = b'\xff' * 3
    if incoming:
        data[68] = 4
    else:
        data[4] = 1
        struct.pack_into('<II', data, 51, 1425, 475)
    return data.hex()


def media():
    """Neither an address nor an operator is supplied by the build."""
    name = b'lte_ims'
    interface = struct.pack('<I16sB', len(name), name, 1)
    return {
        'call_info': '02<local>' + interface.hex(),
        'codec': codec(True),
        'codec_nb': codec(False),
        'dtmf': struct.pack('<BBBHB', 0, 111, 0, 16000, 111).hex(),
        'media_reset': channel(),
        'media_end': channel(True),
        'media_tail': '01<mno>',
        'rtcp': rtp_options(False),
        'rtcp_mt': rtp_options(True),
    }
