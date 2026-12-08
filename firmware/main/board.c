// ESP-IDF adapter. Rust owns signal processing, packet validation and playout.
#include "board.h"
#include <fcntl.h>
#include <stdlib.h>
#include <stdio.h>
#include <string.h>
#include "driver/i2s_std.h"
#include "esp_event.h"
#include "esp_log.h"
#include "esp_netif.h"
#include "esp_random.h"
#include "esp_timer.h"
#include "esp_wifi.h"
#include "freertos/FreeRTOS.h"
#include "freertos/queue.h"
#include "freertos/task.h"
#include "lwip/inet.h"
#include "lwip/sockets.h"
#include "nvs_flash.h"
#include "nvs.h"

static h3_config config;
static i2s_chan_handle_t channel;
static struct sockaddr_in peers[H3_PEERS];
static int sockets[2] = {-1, -1};
static QueueHandle_t blocks;
static const char *tag = "board";
enum { PORT = 38243 };
typedef struct {
    int32_t bclk, ws, data, mclk;
} pins_t;

uint64_t h3_time_us(void) { return (uint64_t)esp_timer_get_time(); }
void h3_random(uint8_t *p, size_t n) { esp_fill_random(p, n); }
void h3_abort(void) { abort(); }
void h3_yield(void) { vTaskDelay(1); }
bool h3_enqueue(const h3_block *b) { return xQueueSend(blocks, b, 0) == pdTRUE; }
bool h3_take(h3_block *b) { return xQueueReceive(blocks, b, 0) == pdTRUE; }
bool h3_adc(int32_t *p) {
    size_t got = 0, bytes = H3_FRAMES * 2 * sizeof(*p);
    return i2s_channel_read(channel, p, bytes, &got, 100) == ESP_OK && got == bytes;
}
bool h3_dac(const int32_t *p) {
    size_t sent = 0, bytes = H3_FRAMES * 2 * sizeof(*p);
    return i2s_channel_write(channel, p, bytes, &sent, 100) == ESP_OK && sent == bytes;
}
void h3_send(bool audio, size_t peer, const uint8_t *p, size_t n) {
    if (peer >= config.peers)
        return;
    struct sockaddr_in to = peers[peer];
    to.sin_port = htons(PORT + (int)audio);
    (void)sendto(sockets[audio], p, n, MSG_DONTWAIT, (struct sockaddr *)&to, sizeof(to));
}
int32_t h3_recv(bool audio, size_t *peer, uint8_t *p, size_t capacity) {
    struct sockaddr_in from;
    socklen_t len = sizeof(from);
    int n = recvfrom(sockets[audio], p, capacity, MSG_DONTWAIT, (struct sockaddr *)&from, &len);
    if (n <= 0 || from.sin_port != htons(PORT + (int)audio))
        return 0;
    for (size_t i = 0; i < config.peers; i++) {
        if (from.sin_addr.s_addr == peers[i].sin_addr.s_addr) {
            *peer = i;
            return n;
        }
    }
    return 0;
}

static bool pin_ok(int pin) {
    // Exposed standard XIAO pads only, excluding strap and console pins.
    return pin == 1 || pin == 2 || (pin >= 4 && pin <= 9);
}
static bool read_pins(nvs_handle_t n, pins_t *p) {
    if (nvs_get_i32(n, "bclk", &p->bclk) != ESP_OK || nvs_get_i32(n, "ws", &p->ws) != ESP_OK ||
        nvs_get_i32(n, "data", &p->data) != ESP_OK)
        return false;
    p->mclk = -1;
    esp_err_t err = nvs_get_i32(n, "mclk", &p->mclk);
    if (err != ESP_OK && (config.role == 1 || err != ESP_ERR_NVS_NOT_FOUND))
        return false;
    int pins[] = {p->bclk, p->ws, p->data, p->mclk};
    for (size_t i = 0; i < 4; i++) {
        if (i == 3 && config.role == 2 && pins[i] == -1)
            continue;
        if (!pin_ok(pins[i]))
            return false;
        for (size_t j = 0; j < i; j++)
            if (pins[j] == pins[i])
                return false;
    }
    return true;
}
static bool read_settings(nvs_handle_t n, pins_t *pins, wifi_config_t *wifi) {
    if (nvs_get_u32(n, "role", &config.role) != ESP_OK || (config.role != 1 && config.role != 2) ||
        nvs_get_u32(n, "peers", &config.peers) != ESP_OK || config.peers < 1 ||
        config.peers > H3_PEERS || (config.role == 2 && config.peers != 1) || !read_pins(n, pins))
        return false;
    config.mode = 2;
    config.gain_percent = 12;
    esp_err_t g = nvs_get_u8(n, "gain", &config.gain_percent),
              m = nvs_get_u8(n, "mode", &config.mode);
    if ((g != ESP_OK && g != ESP_ERR_NVS_NOT_FOUND) ||
        (m != ESP_OK && m != ESP_ERR_NVS_NOT_FOUND) || config.gain_percent > 100 ||
        (config.mode != 1 && config.mode != 2))
        return false;
    for (size_t i = 0; i < config.peers; i++) {
        char key[12], ip[16];
        size_t bytes = sizeof(ip);
        snprintf(key, sizeof(key), "ip%u", (unsigned)i);
        if (nvs_get_str(n, key, ip, &bytes) != ESP_OK ||
            inet_pton(AF_INET, ip, &peers[i].sin_addr) != 1)
            return false;
        peers[i].sin_family = AF_INET;
        peers[i].sin_port = htons(PORT);
        snprintf(key, sizeof(key), "key%u", (unsigned)i);
        bytes = 32;
        if (nvs_get_blob(n, key, config.keys[i], &bytes) != ESP_OK || bytes != 32)
            return false;
        if (i > 0 && (peers[0].sin_addr.s_addr == peers[i].sin_addr.s_addr ||
                      !memcmp(config.keys[0], config.keys[i], 32)))
            return false;
        snprintf(key, sizeof(key), "bus%u", (unsigned)i);
        esp_err_t b = nvs_get_u8(n, key, &config.bus[i]);
        if ((b != ESP_OK && b != ESP_ERR_NVS_NOT_FOUND) || config.bus[i] > 1)
            return false;
    }
    char ssid[33], password[65];
    size_t ss = sizeof(ssid), pw = sizeof(password);
    if (nvs_get_str(n, "ssid", ssid, &ss) != ESP_OK ||
        nvs_get_str(n, "password", password, &pw) != ESP_OK || ss <= 1 || pw < 9)
        return false;
    memcpy(wifi->sta.ssid, ssid, ss - 1);
    memcpy(wifi->sta.password, password, pw - 1);
    wifi->sta.threshold.authmode = WIFI_AUTH_WPA2_PSK;
    return true;
}
static void station_event(void *arg, esp_event_base_t base, int32_t id, void *data) {
    (void)arg;
    (void)base;
    (void)data;
    if (id == WIFI_EVENT_STA_START || id == WIFI_EVENT_STA_DISCONNECTED)
        (void)esp_wifi_connect();
}
static bool networking(const wifi_config_t *wifi) {
    wifi_init_config_t init = WIFI_INIT_CONFIG_DEFAULT();
    if (esp_netif_init() != ESP_OK || esp_event_loop_create_default() != ESP_OK ||
        !esp_netif_create_default_wifi_sta() || esp_wifi_init(&init) != ESP_OK ||
        esp_event_handler_register(WIFI_EVENT, ESP_EVENT_ANY_ID, station_event, NULL) != ESP_OK ||
        esp_wifi_set_storage(WIFI_STORAGE_RAM) != ESP_OK ||
        esp_wifi_set_mode(WIFI_MODE_STA) != ESP_OK ||
        esp_wifi_set_config(WIFI_IF_STA, (wifi_config_t *)wifi) != ESP_OK ||
        esp_wifi_start() != ESP_OK || esp_wifi_set_ps(WIFI_PS_NONE) != ESP_OK)
        return false;
    for (int lane = 0; lane < 2; lane++) {
        sockets[lane] = socket(AF_INET, SOCK_DGRAM, IPPROTO_UDP);
        struct sockaddr_in local = {.sin_family = AF_INET,
                                    .sin_port = htons(PORT + lane),
                                    .sin_addr.s_addr = htonl(INADDR_ANY)};
        if (sockets[lane] < 0 || bind(sockets[lane], (struct sockaddr *)&local, sizeof(local)) != 0)
            return false;
    }
    return true;
}
static bool audio_io(pins_t p) {
    const bool input = config.role == 1;
    i2s_chan_config_t chan = I2S_CHANNEL_DEFAULT_CONFIG(I2S_NUM_AUTO, I2S_ROLE_MASTER);
    chan.dma_desc_num = 4;
    chan.dma_frame_num = H3_FRAMES;
    chan.auto_clear_after_cb = true;
    if (i2s_new_channel(&chan, input ? NULL : &channel, input ? &channel : NULL) != ESP_OK)
        return false;
    i2s_std_config_t std = {.clk_cfg = I2S_STD_CLK_DEFAULT_CONFIG(48000),
                            .slot_cfg = I2S_STD_PHILIPS_SLOT_DEFAULT_CONFIG(
                                I2S_DATA_BIT_WIDTH_32BIT, I2S_SLOT_MODE_STEREO),
                            .gpio_cfg = {.mclk = p.mclk,
                                         .bclk = p.bclk,
                                         .ws = p.ws,
                                         .dout = input ? -1 : p.data,
                                         .din = input ? p.data : -1}};
    return i2s_channel_init_std_mode(channel, &std) == ESP_OK &&
           i2s_channel_enable(channel) == ESP_OK;
}
static void audio_worker(void *arg) {
    (void)h3_audio_task(arg);
    (void)i2s_channel_disable(channel);
    ESP_LOGE(tag, "Audio stopped; inspect hardware and restart");
    vTaskDelete(NULL);
}
static void network_worker(void *arg) {
    h3_network_task(arg);
    vTaskDelete(NULL);
}
void h3_board_start(void) {
    nvs_handle_t n;
    if (nvs_flash_init() != ESP_OK || nvs_open("h3", NVS_READONLY, &n) != ESP_OK) {
        ESP_LOGI(tag, "UNPROVISIONED MUTED");
        return;
    }
    pins_t pins;
    wifi_config_t wifi = {0};
    bool ok = read_settings(n, &pins, &wifi);
    nvs_close(n);
    if (!ok) {
        ESP_LOGE(tag, "Invalid local settings; MUTED");
        return;
    }
    // Transfer only the peer channels actually in use. The trailing PCM bank
    // stays private to the producer on single-peer configurations.
    blocks =
        xQueueCreate(4, offsetof(h3_block, pcm) + config.peers * sizeof(((h3_block *)0)->pcm[0]));
    if (!blocks || !networking(&wifi) || !audio_io(pins)) {
        ESP_LOGE(tag, "Device setup failed; MUTED");
        return;
    }
    if (xTaskCreatePinnedToCore(network_worker, "h3-net", 12288, &config, 8, NULL, 0) != pdPASS ||
        xTaskCreatePinnedToCore(audio_worker, "h3-audio", 24576, &config, 18, NULL, 1) != pdPASS) {
        (void)i2s_channel_disable(channel);
        ESP_LOGE(tag, "Task setup failed; MUTED");
    }
}
