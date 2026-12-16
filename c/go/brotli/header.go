package brotli

import (
	"encoding/binary"
	"encoding/hex"
	"errors"
)

// The payload is three magic bytes, a major version byte, and a base-128 size
// of up to ten bytes. The minor and patch components each take up to two bytes
// and are absent from legacy headers.
const (
	minRawHeaderBytes = 3 + 1 + 1
	maxRawHeaderBytes = 3 + 1 + 10 + 2 + 2
)

// BrotliParseHeader returns the encoder version and uncompressed size hint.
// Legacy headers omit the minor and patch versions, which default to zero.
func BrotliParseHeader(data []byte) (major uint8, minor, patch uint16, size uint64, err error) {
	if len(data) < 4 {
		return 0, 0, 0, 0, errors.New("Insufficient data provided in string: " + hex.EncodeToString(data))
	}
	hdr := uint64(data[0]) + uint64(data[1])*256 + uint64(data[2])*65536 + uint64(data[3])*65536*256
	var bits uint
	if hdr&1 == 0 {
		bits = 1
	} else if (hdr & 15) != 1 {
		bits = 4
	} else if (hdr & 127) != 0x11 {
		bits = 7
	} else {
		bits = 14
	}
	hdr >>= bits
	if (hdr & 1) != 0 {
		return 0, 0, 0, 0, errors.New("Header incorrectly marked as last block")
	}
	hdr >>= 1
	bits += 1
	if (hdr & 3) != 3 {
		return 0, 0, 0, 0, errors.New("Header incorrectly contains file data")
	}
	hdr >>= 2
	bits += 2
	if (hdr & 1) != 0 {
		return 0, 0, 0, 0, errors.New("Reserved 0 metadata bit is set to nonzero value")
	}
	hdr >>= 1
	bits += 1
	if (hdr & 3) != 1 {
		return 0, 0, 0, 0, errors.New("Header should only need 1 byte of length data")
	}
	hdr >>= 2
	bits += 2
	num_raw_header_bytes := 1 + (hdr & 0xff)
	bits += 8
	if num_raw_header_bytes < minRawHeaderBytes || num_raw_header_bytes > maxRawHeaderBytes {
		return 0, 0, 0, 0, errors.New("Header length byte does not describe a magic number header: " + hex.EncodeToString(data[:4]))
	}
	byte_offset := ((uint64(bits) + 7) / 8)
	if uint64(len(data)) < byte_offset+num_raw_header_bytes {
		return 0, 0, 0, 0, errors.New("Insufficient data to accomodate number of raw header bytes " + hex.EncodeToString(data))
	}
	if data[byte_offset] != 0xe1 || data[byte_offset+1] != 0x97 || (data[byte_offset+2]&0xf0) != 0x80 || (data[byte_offset+2]&0xf) > 2 {
		return 0, 0, 0, 0, errors.New("Header does not start with E1978X: " + hex.EncodeToString(data[byte_offset:byte_offset+3]))
	}
	major = data[byte_offset+3]
	fields := data[byte_offset+4 : byte_offset+num_raw_header_bytes]
	size, count := binary.Uvarint(fields)
	if count <= 0 {
		return 0, 0, 0, 0, errors.New("Invalid header size: " + hex.EncodeToString(fields))
	}
	if suffix := fields[count:]; len(suffix) != 0 {
		for _, component := range []*uint16{&minor, &patch} {
			value, count := binary.Uvarint(suffix)
			if count <= 0 || count > 2 || value > 0xfff {
				return 0, 0, 0, 0, errors.New("Invalid minor or patch version in header")
			}
			*component = uint16(value)
			suffix = suffix[count:]
		}
		if len(suffix) != 0 {
			return 0, 0, 0, 0, errors.New("Unexpected bytes after header version")
		}
	}
	return major, minor, patch, size, nil
}
