idf_component_register(SRCS "board.c" "main.c" INCLUDE_DIRS "." REQUIRES esp_driver_i2s esp_wifi esp_netif esp_event esp_timer nvs_flash lwip)
set(RUST_ARCHIVE "${CMAKE_CURRENT_LIST_DIR}/../rust/target/xtensa-esp32s3-none-elf/release/libh3_firmware.a")
add_prebuilt_library(h3_firmware "${RUST_ARCHIVE}")
target_link_libraries(${COMPONENT_LIB} PUBLIC h3_firmware)
