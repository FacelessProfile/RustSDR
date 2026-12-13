/*
 * RP2040 firmware for the SX1278 bench receiver and display
 *
 * Newline-terminated USB commands configure the radio pins and select FSK
 * for desktop frames or the chip LoRa mode for separate bench tests
 * The radio loop services a limited amount of serial input per iteration
 * so it can keep polling the packet-ready interrupt pin
 * A transmit command requires a fresh arm and consumes it on use
 *
 * Receive restarts after reading the radio FIFO so frame handling and
 * display updates run with the radio already listening again
 * In FSK mode it forwards fixed-length frames to the image assembler and
 * updates the ST7789 only after the complete image has decoded
 */

#include <Adafruit_ST7789.h>
#include <RadioLib.h>
#include <SPI.h>
#include <cmath>
#include "image_decode.h"

constexpr int8_t MinPowerDbm = 2;  // SX1278 PA_BOOST
constexpr uint32_t TxTimeoutMs = 1000;
constexpr uint32_t ArmTimeoutMs = 10000;
constexpr uint32_t TxIntervalMs = 150;
enum class State { Idle, Rx, Tx };

SX1278* radio = nullptr;
int dio0 = -1;
bool configured = false;
bool fsk = false;
bool armed = false;
uint32_t armedAt = 0;
uint32_t txStarted = 0;
uint32_t lastTx = 0;
State state = State::Idle;
char line[520];
size_t used = 0;
bool discard = false;
Adafruit_ST7789 lcd(&SPI1, 9, 8, 12);
ImageFrames image;
uint16_t pixels[ScreenWidth * ScreenHeight];

void report(int code) {
  if (code == RADIOLIB_ERR_NONE) {
    Serial.println("OK");
  } else {
    Serial.print("ERR ");
    Serial.println(code);
  }
}

int nibble(char digit) {
  if (digit >= '0' && digit <= '9') return digit - '0';
  if (digit >= 'a' && digit <= 'f') return digit - 'a' + 10;
  if (digit >= 'A' && digit <= 'F') return digit - 'A' + 10;
  return -1;
}

void setupPins(const char* args) {
  int pins[6];
  char extra;
  if (radio || sscanf(args, "%d %d %d %d %d %d %c",
      &pins[0], &pins[1], &pins[2], &pins[3], &pins[4], &pins[5], &extra) != 6) {
    Serial.println("ERR PINS sck miso mosi nss reset dio0");
    return;
  }
  for (int i = 0; i < 6; ++i) {
    if (pins[i] < 0 || pins[i] > 29) {
      Serial.println("ERR GPIO range");
      return;
    }
    for (int j = 0; j < i; ++j) {
      if (pins[i] == pins[j]) {
        Serial.println("ERR repeated GPIO");
        return;
      }
    }
  }
  if (!SPI.setSCK(pins[0]) || !SPI.setRX(pins[1]) || !SPI.setTX(pins[2])) {
    Serial.println("ERR select SPI0-capable GPIO");
    return;
  }
  SPI.begin();
  dio0 = pins[5];
  radio = new SX1278(new Module(pins[3], dio0, pins[4], RADIOLIB_NC));
  Serial.println("OK pins");
}

int configure(bool useFsk, uint32_t frequency) {
  if (!useFsk) {
    ConfigLoRa_t config;
    config.frequency = frequency;
    config.bandwidth = 125000;
    config.spreadingFactor = 7;
    config.codingRate = 5;
    config.syncWord = 0x12;
    config.preambleLength = 8;
    config.power = MinPowerDbm;
    return radio->begin(config);
  }
  ConfigFSK_t config;
  config.frequency = frequency;
  config.bitRate = 15625;
  config.frequencyDeviation = 12500;
  config.receiverBandwidth = 125000;
  config.preambleLength = 64;
  config.power = MinPowerDbm;
  uint8_t sync[] = {0xd3, 0x91, 0x67, 0xb2};
  int code = radio->beginFSK(config);
  if (!code) code = radio->setDataShaping(RADIOLIB_SHAPING_NONE);
  if (!code) code = radio->setEncoding(RADIOLIB_ENCODING_NRZ);
  if (!code) code = radio->setCRC(false);
  if (!code) code = radio->disableAddressFiltering();
  if (!code) code = radio->setSyncWord(sync, sizeof(sync));
  if (!code) code = radio->fixedPacketLengthMode(FskLength);
  return code;
}

void sendPacket(const char* hex) {
  if (state != State::Idle || !armed || millis() - armedAt > ArmTimeoutMs) {
    Serial.println("ERR stop RX and arm once per packet");
    return;
  }
  armed = false;
  const size_t digits = strlen(hex);
  if (digits == 0 || digits > 510 || digits % 2 || (fsk && digits != 2 * FskLength)) {
    Serial.println("ERR packet length");
    return;
  }
  uint8_t bytes[255];
  for (size_t i = 0; i < digits / 2; ++i) {
    const int high = nibble(hex[2 * i]);
    const int low = nibble(hex[2 * i + 1]);
    if (high < 0 || low < 0) {
      Serial.println("ERR hex");
      return;
    }
    bytes[i] = (high << 4) | low;
  }
  if (millis() - lastTx < TxIntervalMs) {
    Serial.println("ERR wait between packets");
    return;
  }
  const int code = radio->startTransmit(bytes, digits / 2);
  if (code != RADIOLIB_ERR_NONE) {
    radio->standby();
    report(code);
    return;
  }
  txStarted = millis();
  lastTx = txStarted;
  state = State::Tx;
}

void command(char* text) {
  if (!strncmp(text, "PINS ", 5)) {
    setupPins(text + 5);
  } else if (!strcmp(text, "HELP")) {
    Serial.println("PINS sck miso mosi nss reset dio0 | FSK Hz | LORA Hz | RX | STOP | ARM | TX hex");
  } else if (!radio) {
    Serial.println("ERR configure PINS first");
  } else if (!strcmp(text, "STOP")) {
    armed = false;
    state = State::Idle;
    image.reset();
    report(radio->standby());
  } else if (state == State::Tx) {
    Serial.println("ERR TX busy");
  } else if (!strncmp(text, "FSK ", 4) || !strncmp(text, "LORA ", 5)) {
    armed = false;
    const bool useFsk = text[0] == 'F';
    char* end;
    const unsigned long hz = strtoul(text + (useFsk ? 4 : 5), &end, 10);
    if (*end || hz < 410000000UL || hz > 525000000UL) {
      Serial.println("ERR frequency in Hz");
      return;
    }
    if (configured) radio->standby();
    state = State::Idle;
    image.reset();
    const int code = configure(useFsk, hz);
    configured = code == RADIOLIB_ERR_NONE;
    fsk = useFsk;
    report(code);
  } else if (!configured) {
    Serial.println("ERR configure FSK or LORA first");
  } else if (!strcmp(text, "RX")) {
    armed = false;
    const int code = radio->startReceive();
    state = code == RADIOLIB_ERR_NONE ? State::Rx : State::Idle;
    report(code);
  } else if (!strcmp(text, "ARM") && state == State::Idle) {
    armed = true;
    armedAt = millis();
    Serial.println("OK armed one packet at 2 dBm");
  } else if (!strncmp(text, "TX ", 3)) {
    sendPacket(text + 3);
  } else {
    Serial.println("ERR command");
  }
}

void setup() {
  Serial.begin(115200);
  SPI1.setSCK(10);
  SPI1.setTX(11);
  SPI1.setRX(NOPIN);
  pinMode(2, OUTPUT);
  lcd.init(ScreenHeight, ScreenWidth);
  lcd.setRotation(1);
  lcd.fillScreen(ST77XX_BLACK);
  lcd.setTextSize(2);
  lcd.setTextColor(ST77XX_WHITE);
  lcd.setCursor(12, 45);
  lcd.println("Rust SDR Lab");
  lcd.setCursor(12, 72);
  lcd.println("USB: FSK / RX");
  digitalWrite(2, HIGH);
}

void loop() {
  // Read a bounded batch so USB input can't delay radio polling indefinitely
  for (int i = 0; i < 64 && Serial.available(); ++i) {
    const char ch = Serial.read();
    if (ch == '\r') continue;
    if (ch == '\n') {
      line[used] = '\0';
      if (discard) Serial.println("ERR line too long");
      else if (used) command(line);
      used = 0;
      discard = false;
    } else if (used + 1 < sizeof(line) && !discard) {
      line[used++] = ch;
    } else {
      discard = true;
      armed = false;
    }
  }

  if (state == State::Tx) {
    if (digitalRead(dio0)) {
      report(radio->finishTransmit());
      state = State::Idle;
    } else if (millis() - txStarted >= TxTimeoutMs) {
      radio->standby();
      state = State::Idle;
      Serial.println("ERR TX timeout");
    }
  } else if (state == State::Rx && digitalRead(dio0)) {
    uint8_t frame[FskLength];
    uint8_t lora[255];
    const size_t count = fsk ? FskLength : radio->getPacketLength();
    uint8_t* bytes = fsk ? frame : lora;
    const int code = radio->readData(bytes, count);
    const int restart = radio->startReceive();
    if (restart != RADIOLIB_ERR_NONE) {
      state = State::Idle;
      report(restart);
    }
    if (code == RADIOLIB_ERR_NONE) {
      // Skip FSK hex logs if the whole line won't fit in the USB TX buffer
      if (!fsk || Serial.availableForWrite() >= int(2 * count + 5)) {
        const char alphabet[] = "0123456789abcdef";
        char hex[2 * sizeof(lora) + 1];
        for (size_t i = 0; i < count; ++i) {
          hex[2 * i] = alphabet[bytes[i] >> 4];
          hex[2 * i + 1] = alphabet[bytes[i] & 15];
        }
        hex[2 * count] = '\0';
        Serial.print("RX ");
        Serial.println(hex);
      }
      const auto format = fsk ? image.push(frame) : ImageFormat::None;
      if (format != ImageFormat::None) {
        if (decodeImage(format, image.data(), image.size(), pixels)) {
          lcd.drawRGBBitmap(0, 0, pixels, ScreenWidth, ScreenHeight);
          Serial.println("IMAGE OK");
        } else {
          Serial.println("ERR IMAGE decode or dimensions");
        }
      }
    } else {
      report(code);
    }
  }
}
