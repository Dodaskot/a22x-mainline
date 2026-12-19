/* Independent libcallaudio client. Requires two explicitly private sockets. */
#include <libcallaudio.h>
#include <glib.h>
#include <string.h>

static void check_address(const char *variable) {
    const char *address = g_getenv(variable);
    g_assert_nonnull(address);
    g_assert_true(g_regex_match_simple("\\Aunix:path=/tmp/a22x-v5-bus-[a-zA-Z0-9_]{6,}/bus\\z",
                                       address, 0, 0));
}

static void expect_state(unsigned mode, unsigned speaker, unsigned mic) {
    gint64 end = g_get_monotonic_time() + 1500000;
    do {
        while (g_main_context_iteration(NULL, FALSE));
        if (call_audio_get_audio_mode() == mode && call_audio_get_speaker_state() == speaker &&
            call_audio_get_mic_state() == mic) return;
        g_usleep(1000);
    } while (g_get_monotonic_time() < end);
    g_error("libcallaudio did not confirm the requested state");
}

int main(void) {
    check_address("DBUS_SESSION_BUS_ADDRESS");
    check_address("DBUS_SYSTEM_BUS_ADDRESS");
    g_assert_cmpstr(g_getenv("DBUS_SESSION_BUS_ADDRESS"), !=, g_getenv("DBUS_SYSTEM_BUS_ADDRESS"));
    GError *error = NULL;
    g_assert_true(call_audio_init(&error));
    g_assert_no_error(error);
    g_assert_true(call_audio_is_inited());
    expect_state(0, 0, 1);
    g_assert_true(call_audio_select_mode(CALL_AUDIO_MODE_CALL, &error));
    g_assert_no_error(error);
    expect_state(1, 0, 1);
    g_assert_true(call_audio_enable_speaker(TRUE, &error));
    g_assert_no_error(error);
    expect_state(1, 1, 1);
    g_assert_true(call_audio_mute_mic(TRUE, &error));
    g_assert_no_error(error);
    expect_state(1, 1, 0);
    g_assert_true(call_audio_select_mode(CALL_AUDIO_MODE_DEFAULT, &error));
    g_assert_no_error(error);
    expect_state(0, 0, 1);
    call_audio_deinit();
    g_print("CALLAUDIO_CLIENT_OK\n");
    return 0;
}
