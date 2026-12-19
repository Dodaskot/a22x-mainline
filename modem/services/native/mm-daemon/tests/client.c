/* Independent libmm-glib discovery and typed Simple.GetStatus projection. */
#include <libmm-glib.h>
#include <string.h>

int main(void) {
    const char *address = g_getenv("DBUS_SYSTEM_BUS_ADDRESS");
    g_assert_nonnull(address);
    g_assert_cmpstr(address, ==, g_getenv("DBUS_SESSION_BUS_ADDRESS"));
    g_assert_true(g_regex_match_simple("\\Aunix:path=/tmp/a22x-v5-bus-[a-zA-Z0-9_]{6,}/bus\\z",
                                       address, 0, 0));
    g_autoptr(GError) error = NULL;
    g_autoptr(GDBusConnection) connection = g_dbus_connection_new_for_address_sync(
        address, G_DBUS_CONNECTION_FLAGS_AUTHENTICATION_CLIENT |
                 G_DBUS_CONNECTION_FLAGS_MESSAGE_BUS_CONNECTION,
        NULL, NULL, &error);
    g_assert_no_error(error);
    g_autoptr(MMManager) manager = mm_manager_new_sync(connection,
        G_DBUS_OBJECT_MANAGER_CLIENT_FLAGS_DO_NOT_AUTO_START, NULL, &error);
    g_assert_no_error(error);
    GList *objects = g_dbus_object_manager_get_objects(G_DBUS_OBJECT_MANAGER(manager));
    g_assert_cmpuint(g_list_length(objects), ==, 2);
    unsigned found = 0;
    for (GList *item = objects; item; item = item->next) {
        MMObject *obj = MM_OBJECT(item->data);
        MMModem *modem = mm_object_peek_modem(obj);
        MMModem3gpp *gpp = mm_object_peek_modem_3gpp(obj);
        MMModemSimple *simple = mm_object_peek_modem_simple(obj);
        g_assert_nonnull(modem);
        g_assert_nonnull(gpp);
        g_assert_nonnull(simple);
        const char *device = mm_modem_get_device_identifier(modem);
        unsigned slot = !g_strcmp0(device,"a22x-modem") ? 1 :
                        !g_strcmp0(device,"a22x-slot2") ? 2 : 0;
        g_assert_cmpuint(slot, >, 0);
        g_assert_false(found & slot);
        found |= slot;
        g_autoptr(MMSim) sim = mm_modem_get_sim_sync(modem, NULL, &error);
        g_assert_no_error(error);
        g_assert_nonnull(sim);
        g_assert_true(mm_sim_get_active(sim));
        g_assert_cmpstr(mm_modem_get_sim_path(modem), ==, mm_sim_get_path(sim));
        g_assert_cmpuint(mm_modem_get_primary_sim_slot(modem), ==, slot == 1 ? 1 : 0);
        g_autoptr(MMSimpleStatus) status = mm_modem_simple_get_status_sync(simple, NULL, &error);
        g_assert_no_error(error);
        g_assert_nonnull(status);
        g_assert_cmpint(mm_simple_status_get_state(status), ==, MM_MODEM_STATE_REGISTERED);
        g_assert_cmpint(mm_modem_get_state(modem), ==, mm_simple_status_get_state(status));
        g_assert_cmpuint(mm_simple_status_get_access_technologies(status), ==, MM_MODEM_ACCESS_TECHNOLOGY_LTE);
        g_assert_cmpuint(mm_modem_get_access_technologies(modem), ==, mm_simple_status_get_access_technologies(status));
        MMModem3gppRegistrationState reg = mm_simple_status_get_3gpp_registration_state(status);
        g_assert_cmpint(reg, ==, slot == 1 ? MM_MODEM_3GPP_REGISTRATION_STATE_HOME :
                                                MM_MODEM_3GPP_REGISTRATION_STATE_ROAMING);
        g_assert_cmpint(mm_modem_3gpp_get_registration_state(gpp), ==, reg);
    }
    g_list_free_full(objects,g_object_unref);
    g_assert_cmpuint(found, ==, 3);
    g_print("MM_CLIENT_OK\n");
    return 0;
}
