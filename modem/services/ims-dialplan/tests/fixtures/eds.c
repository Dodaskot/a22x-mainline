// Test-only stand-in for the three EDS symbols resolved by Rust and Python.
// Synthetic NANP 555-01xx destinations exercise parse, format and fallback.
#include <stdlib.h>
#include <string.h>

static int live;

void *e_phone_number_from_string(const char *digits, const char *region, void **error) {
    if (error || strcmp(region, "US") || strncmp(digits, "202555012", 9) ||
        strlen(digits) != 10)
        return NULL;
    ++live;
    return strdup(digits);
}

char *e_phone_number_to_string(const char *parsed, int format) {
    if (format != 0) abort();
    switch (parsed[9]) {
    case '3': return strdup("+12025550123");
    case '4': return strdup("+0000000");
    case '5': return strdup("");
    default: return NULL;
    }
}

void e_phone_number_free(void *parsed) {
    if (!parsed || !live) abort();
    --live;
    free(parsed);
}

__attribute__((destructor)) static void check_balance(void) {
    if (live) abort();
}

#ifdef TEST_GLIB
// The isolated ARM cross sysroot has no GLib.
void g_free(void *ptr) {
    free(ptr);
}
#endif
