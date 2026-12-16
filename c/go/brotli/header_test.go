package brotli

import "testing"

// A magic number header as BrotliWriteMetadataMetaBlock writes it for the
// default window: the window bits, then the metadata meta-block header
// carrying lengthByte, then the payload at the next byte boundary.
func magicNumberHeader(lengthByte byte, payload ...byte) []byte {
	return append([]byte{0x6b, 0x01 | (lengthByte&0x3f)<<2, lengthByte >> 6}, payload...)
}

func TestParseHeaderRejectsHeadersThatLieAboutTheirLength(t *testing.T) {
	for _, data := range [][]byte{
		// A length byte of 0, 1 or 2 claims a payload too short to hold the
		// magic bytes, the version and a size, which used to be read anyway.
		{0x2c, 0x00, 0x00, 0x00},
		{0x2c, 0x00, 0xe1, 0x97},
		magicNumberHeader(0, 0xe1, 0x97, 0x81, 0x01),
		magicNumberHeader(1, 0xe1, 0x97, 0x81, 0x01),
		magicNumberHeader(2, 0xe1, 0x97, 0x81, 0x01),
		// Eleven size bytes: the shifts past bit 63 were dropped, so the size
		// came back as 0.
		magicNumberHeader(14, 0xe1, 0x97, 0x81, 0x01,
			0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x01),
		// Ten size bytes whose value does not fit in a uint64; the sum wrapped.
		magicNumberHeader(13, 0xe1, 0x97, 0x81, 0x01,
			0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x7f),
	} {
		if _, _, _, _, err := BrotliParseHeader(data); err == nil {
			t.Errorf("accepted malformed header %x", data)
		}
	}
}

func TestParseHeaderReadsEverySizeEncoding(t *testing.T) {
	for _, testCase := range []struct {
		sizeBytes []byte
		size      uint64
	}{
		{[]byte{0x00}, 0},
		{[]byte{0x7f}, 127},
		{[]byte{0x80, 0x01}, 128},
		{[]byte{0xe8, 0x99, 0xf4, 0x01}, 4001000},
		{[]byte{0x80, 0x80, 0x80, 0x80, 0x08}, 1 << 31},
		{[]byte{0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x01}, 1 << 63},
	} {
		payload := append([]byte{0xe1, 0x97, 0x81, 0x01}, testCase.sizeBytes...)
		data := magicNumberHeader(byte(3+len(testCase.sizeBytes)), payload...)
		major, minor, patch, size, err := BrotliParseHeader(data)
		if err != nil {
			t.Errorf("rejected header %x: %v", data, err)
			continue
		}
		if major != 1 || minor != 0 || patch != 0 || size != testCase.size {
			t.Errorf("header %x parsed as version %d.%d.%d size %d, want version 1.0.0 size %d",
				data, major, minor, patch, size, testCase.size)
		}
	}
}

func TestParseHeaderReadsSizeBeforeSemverSuffix(t *testing.T) {
	data := magicNumberHeader(17, 0xe1, 0x97, 0x81, 0x09,
		0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01,
		0xff, 0x1f, 0x80, 0x01)
	major, minor, patch, size, err := BrotliParseHeader(data)
	if err != nil || major != 9 || minor != 4095 || patch != 128 || size != ^uint64(0) {
		t.Fatalf("parsed header as %d.%d.%d, size %d, error %v", major, minor, patch, size, err)
	}
}
