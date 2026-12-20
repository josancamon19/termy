// Optional standalone counterpart to session::guard::tests::parser_latency.
// Build against the macOS slice of the official libghostty-vt XCFramework.
#include <ghostty/vt.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#define CHECK(expr) do { if (!(expr)) { fprintf(stderr, "Failed %s\n", #expr); return 1; } } while (0)

int main(void) {
    static uint8_t data[16384 * 62];
    for (size_t i = 0; i < sizeof(data); i += 62) {
        for (size_t j = 0; j < 60; j += 10)
            memcpy(&data[i + j], "0123456789", 10);
        memcpy(&data[i + 60], "\r\n", 2);
    }
    for (int i = 0; i < 14; ++i) {
        GhosttyTerminal term;
        size_t history = 100;
        CHECK(ghostty_terminal_new(NULL, &term, 80, 24) == GHOSTTY_SUCCESS);
        CHECK(ghostty_terminal_set(term, GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_LINES,
                                   &history) == GHOSTTY_SUCCESS);
        const size_t block = 16384;
        const uint64_t begin = clock_gettime_nsec_np(CLOCK_MONOTONIC);
        for (size_t pos = 0; pos < sizeof(data); pos += block)
            ghostty_terminal_vt_write(term, data + pos, block);
        const uint64_t elapsed = clock_gettime_nsec_np(CLOCK_MONOTONIC) - begin;
        uint16_t x, y;
        CHECK(ghostty_terminal_get(term, GHOSTTY_TERMINAL_DATA_CURSOR_X, &x) == GHOSTTY_SUCCESS);
        CHECK(ghostty_terminal_get(term, GHOSTTY_TERMINAL_DATA_CURSOR_Y, &y) == GHOSTTY_SUCCESS);
        CHECK(x == 0 && y == 23);
        GhosttyGridRef ref = {0};
        GhosttyPoint point = {.tag = GHOSTTY_POINT_TAG_ACTIVE,
                              .value = {.coordinate = {.x = 59, .y = 22}}};
        CHECK(ghostty_terminal_grid_ref(term, point, &ref) == GHOSTTY_SUCCESS);
        uint32_t ch;
        size_t len;
        CHECK(ghostty_grid_ref_graphemes(&ref, &ch, 1, &len) == GHOSTTY_SUCCESS);
        CHECK(len == 1 && ch == '9');
        ghostty_terminal_free(term);
        if (i != 0)
            printf("%.6f\n", elapsed / 1e6);
    }
    return 0;
}
