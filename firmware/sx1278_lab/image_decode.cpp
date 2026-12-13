/*
 * PNGdec and JPEGDEC adapters for the RP2040 display
 *
 * Decoder callbacks write PNG rows and JPEG blocks directly into the
 * caller-owned RGB565 buffer to avoid allocating a second framebuffer
 * Images are centered on a cleared background at their original size
 * The decoder accepts non-interlaced PNG and baseline JPEG that fit the screen
 *
 * Callbacks verify their output bounds before writing
 * A decode succeeds only if the library reports success and the pixel
 * count matches the declared image dimensions
 * The firmware calls the shared decoder instances one image at a time
 */

#include "image_decode.h"

#include <JPEGDEC.h>
// Clear JPEGDEC's macros before PNGdec defines the same names
#undef INTELSHORT
#undef INTELLONG
#undef MOTOSHORT
#undef MOTOLONG
#undef REGISTER_WIDTH
#include <PNGdec.h>

namespace {

PNG png;
JPEGDEC jpeg;

struct Canvas {
  uint16_t* pixels;
  int width;
  int height;
  int written = 0;

  bool fits() const {
    return width > 0 && width <= ScreenWidth && height > 0 && height <= ScreenHeight;
  }

  uint16_t* at(int x, int y) const {
    return pixels + ((ScreenHeight - height) / 2 + y) * ScreenWidth +
           (ScreenWidth - width) / 2 + x;
  }
};

int drawPng(PNGDRAW* row) {
  auto& canvas = *static_cast<Canvas*>(row->pUser);
  if (row->y < 0 || row->y >= canvas.height || row->iWidth != canvas.width) return 0;
  png.getLineAsRGB565(row, canvas.at(0, row->y), PNG_RGB565_LITTLE_ENDIAN, 0);
  canvas.written += row->iWidth;
  return 1;
}

int drawJpeg(JPEGDRAW* block) {
  auto& canvas = *static_cast<Canvas*>(block->pUser);
  const int width = block->iWidthUsed;
  const int height = block->iHeight;
  if (block->x < 0 || block->y < 0 || width <= 0 || height <= 0 ||
      block->x + width > canvas.width || block->y + height > canvas.height ||
      width > block->iWidth) {
    return 0;
  }
  for (int row = 0; row < height; ++row) {
    memcpy(canvas.at(block->x, block->y + row), block->pPixels + row * block->iWidth,
           width * sizeof(uint16_t));
  }
  canvas.written += width * height;
  return 1;
}

}  // namespace

bool decodeImage(ImageFormat format, uint8_t* bytes, size_t size, uint16_t* pixels) {
  memset(pixels, 0, ScreenWidth * ScreenHeight * sizeof(uint16_t));
  if (format == ImageFormat::Png) {
    if (png.openRAM(bytes, size, drawPng) != PNG_SUCCESS) return false;
    Canvas canvas{pixels, png.getWidth(), png.getHeight()};
    const bool success = canvas.fits() && !png.isInterlaced() &&
                         png.decode(&canvas, PNG_CHECK_CRC) == PNG_SUCCESS &&
                         canvas.written == canvas.width * canvas.height;
    png.close();
    return success;
  }
  if (format == ImageFormat::Jpeg) {
    if (!jpeg.openRAM(bytes, size, drawJpeg)) return false;
    Canvas canvas{pixels, jpeg.getWidth(), jpeg.getHeight()};
    jpeg.setUserPointer(&canvas);
    jpeg.setPixelType(RGB565_LITTLE_ENDIAN);
    const bool success = canvas.fits() && jpeg.getJPEGType() == JPEG_MODE_BASELINE &&
                         jpeg.decode(0, 0, 0) && canvas.written == canvas.width * canvas.height;
    jpeg.close();
    return success;
  }
  return false;
}
