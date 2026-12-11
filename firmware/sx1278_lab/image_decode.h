#pragma once

#include "image_frames.h"

constexpr int ScreenWidth = 240;
constexpr int ScreenHeight = 135;

// Decode into the RGB565 screen buffer so the caller can draw the whole image at once
bool decodeImage(ImageFormat format, uint8_t* bytes, size_t size, uint16_t* pixels);
