#include "board.h"
#include <stdlib.h>
#include "esp_heap_caps.h"
#include "esp_log.h"
#include "esp_timer.h"
#include "freertos/FreeRTOS.h"
#include "freertos/task.h"

void app_main(void) {
    size_t before = heap_caps_get_free_size(MALLOC_CAP_INTERNAL | MALLOC_CAP_8BIT);
    if (!h3_self_test()) {
        ESP_LOGE("home3und", "SELFTEST FAIL");
        return;
    }
    ESP_LOGI("home3und", "SELFTEST PASS internal_free_before=%u after=%u stack_free=%u",
             (unsigned)before,
             (unsigned)heap_caps_get_free_size(MALLOC_CAP_INTERNAL | MALLOC_CAP_8BIT),
             (unsigned)uxTaskGetStackHighWaterMark(NULL));
    h3_board_start();
}
