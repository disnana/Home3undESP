#pragma once
#include <stdint.h>
#include <stdbool.h>
#include <stddef.h>

enum { H3_FRAMES = 120, H3_PEERS = 2 };
typedef struct {
    uint32_t role, peers;
    uint8_t keys[H3_PEERS][32], bus[H3_PEERS], gain_percent, mode;
} h3_config;
typedef struct {
    uint64_t seq, arrival;
    int64_t clock_offset;
    uint32_t epoch;
    int16_t pcm[H3_PEERS][H3_FRAMES][2];
} h3_block;
_Static_assert(sizeof(h3_config) == 76, "Rust Config ABI");
_Static_assert(offsetof(h3_block, pcm) == 28, "Rust Block ABI");

bool h3_self_test(void);
bool h3_audio_task(const h3_config *);
void h3_network_task(const h3_config *);
void h3_board_start(void);
