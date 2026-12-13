/*
 * Interface for decoding an assembled image into the display buffer
 *
 * Provide the format and the complete compressed image for the duration
 * of the call along with room for ScreenWidth times ScreenHeight RGB565 pixels
 * The caller supplies the framebuffer so the display driver can submit it
 * in one update once decoding succeeds
 * Use the output only on success since a failed decode can leave partial pixels
 */

#pragma once

#include "image_frames.h"

constexpr int ScreenWidth = 240;
constexpr int ScreenHeight = 135;

// Decode into the RGB565 screen buffer so the caller can draw the whole image at once
bool decodeImage(ImageFormat format, uint8_t* bytes, size_t size, uint16_t* pixels);
