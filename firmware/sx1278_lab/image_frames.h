/*
 * Image reassembly for the desktop FSK wire format
 *
 * The receiver accepts one image at a time into a fixed 10 KiB buffer
 * A flag per 43-byte fragment lets repeated passes supply missing pieces
 * without keeping a second copy of the image
 * A change in message ID, length or checksum starts a new assembly
 *
 * The little-endian frame header and frame CRC are checked before copying
 * payload data and the image CRC is checked after the last missing piece
 * A successful push returns the format detected in the first fragment
 * The caller consumes that image before accepting a new message into the buffer
 */

#pragma once

#include <stddef.h>
#include <stdint.h>
#include <string.h>

constexpr size_t FskLength = 64;
enum class ImageFormat { None, Png, Jpeg };

class ImageFrames {
 public:
  static constexpr size_t MaxSize = 10 * 1024;

  ImageFormat push(const uint8_t (&frame)[FskLength]) {
    const size_t size = read32(frame + 9);
    const size_t index = read16(frame + 5);
    const size_t count = read16(frame + 7);
    if (frame[0] != 2 || size == 0 || size > MaxSize ||
        count != (size + Payload - 1) / Payload || index >= count ||
        crc32(frame, 60) != read32(frame + 60)) {
      return ImageFormat::None;
    }

    const uint32_t id = read32(frame + 1);
    const uint32_t checksum = read32(frame + 13);
    if (size != size_ || id != id_ || checksum != checksum_) {
      reset();
      size_ = size;
      id_ = id;
      checksum_ = checksum;
    }
    if (finished_ || seen_[index]) return ImageFormat::None;

    const size_t offset = index * Payload;
    const size_t length = size - offset < Payload ? size - offset : Payload;
    memcpy(data_ + offset, frame + 17, length);
    seen_[index] = true;
    ++received_;

    if (index == 0) {
      format_ = detectFormat();
      if (format_ == ImageFormat::None) finished_ = true;
    }
    if (finished_ || received_ != count) return ImageFormat::None;
    if (crc32(data_, size) != checksum_) {
      reset();
      return ImageFormat::None;
    }

    finished_ = true;
    return format_;
  }

  void reset() {
    size_ = 0;
    received_ = 0;
    finished_ = false;
    format_ = ImageFormat::None;
    memset(seen_, 0, sizeof(seen_));
  }

  uint8_t* data() { return data_; }
  size_t size() const { return size_; }

 private:
  static constexpr size_t Payload = 43;
  uint8_t data_[MaxSize];
  bool seen_[(MaxSize + Payload - 1) / Payload];
  size_t size_ = 0;
  size_t received_ = 0;
  uint32_t id_ = 0;
  uint32_t checksum_ = 0;
  bool finished_ = false;
  ImageFormat format_ = ImageFormat::None;

  static uint16_t read16(const uint8_t* bytes) {
    return uint16_t(bytes[0]) | (uint16_t(bytes[1]) << 8);
  }

  static uint32_t read32(const uint8_t* bytes) {
    return read16(bytes) | (uint32_t(read16(bytes + 2)) << 16);
  }

  static uint32_t crc32(const uint8_t* bytes, size_t size) {
    uint32_t crc = 0xffffffff;
    while (size--) {
      crc ^= *bytes++;
      for (int bit = 0; bit < 8; ++bit) {
        crc = (crc >> 1) ^ ((crc & 1) ? 0xedb88320 : 0);
      }
    }
    return ~crc;
  }

  ImageFormat detectFormat() const {
    const uint8_t png[] = {0x89, 'P', 'N', 'G', 0x0d, 0x0a, 0x1a, 0x0a};
    const uint8_t jpeg[] = {0xff, 0xd8, 0xff};
    if (size_ >= sizeof(png) && memcmp(data_, png, sizeof(png)) == 0) {
      return ImageFormat::Png;
    }
    if (size_ >= sizeof(jpeg) && memcmp(data_, jpeg, sizeof(jpeg)) == 0) {
      return ImageFormat::Jpeg;
    }
    return ImageFormat::None;
  }
};
