/* SPDX-License-Identifier: GPL-3.0-or-later
 * Only for a private synthetic session. No command accepts a target. */
#include "calls-application.h"
#include "calls-new-call-box.h"
#include "calls-plugin-manager.h"
#include "calls-manager.h"
#include "calls-ui-call-data.h"
#include <stdio.h>
#include <string.h>

static CallsApplication *application;
static CallsNewCallBox *box;
static AdwComboRow *selector;
static AdwSwitchRow *preference;
static char *remembered;

static GVariant *
owner (GDBusConnection *bus,
       const char      *name)
{
  return g_dbus_connection_call_sync (bus, "org.freedesktop.DBus", "/org/freedesktop/DBus",
                                      "org.freedesktop.DBus", "GetNameOwner",
                                      g_variant_new ("(s)", name), G_VARIANT_TYPE ("(s)"),
                                      G_DBUS_CALL_FLAGS_NO_AUTO_START, 1000, NULL, NULL);
}

static gboolean
private_replay (void)
{
  const char *address = g_getenv ("DBUS_SYSTEM_BUS_ADDRESS");
  g_autoptr (GDBusConnection) bus = NULL;
  g_autoptr (GVariant) replay = NULL;
  g_autoptr (GVariant) mm = NULL;

  if (!address || !g_str_has_prefix (address, "unix:path=/tmp/a22x-v5-bus-") ||
      !g_str_has_suffix (address, "/bus") || strpbrk (address, ";,%") ||
      g_strcmp0 (address, g_getenv ("DBUS_SESSION_BUS_ADDRESS")) != 0)
    return FALSE;
  bus = g_bus_get_sync (G_BUS_TYPE_SYSTEM, NULL, NULL);
  if (!bus)
    return FALSE;
  replay = owner (bus, "org.a22x.Replay1");
  mm = owner (bus, "org.freedesktop.ModemManager1");
  return replay && mm && g_variant_equal (replay, mm);
}

static GtkWidget *
find_widget (GtkWidget *root)
{
  if (CALLS_IS_NEW_CALL_BOX (root))
    return root;
  for (GtkWidget *w = gtk_widget_get_first_child (root); w; w = gtk_widget_get_next_sibling (w)) {
    GtkWidget *found = find_widget (w);
    if (found)
      return found;
  }
  return NULL;
}

static int
line (CallsOrigin *origin)
{
  g_autofree char *name = NULL;
  if (!origin)
    return 0;
  name = calls_origin_get_name (origin);
  /* Expected labels in this fixture only. Production code never parses them. */
  if (g_strcmp0 (name, "Line 1") == 0)
    return 1;
  if (g_strcmp0 (name, "Line 2") == 0)
    return 2;
  return 3;
}

static gboolean
command (GIOChannel   *channel,
         GIOCondition  condition,
         gpointer      unused)
{
  g_autofree char *text = NULL;
  CallsManager *manager = calls_manager_get_default ();
  GListModel *origins = calls_manager_get_origins (manager);
  guint count = g_list_model_get_n_items (origins);
  guint selected = adw_combo_row_get_selected (selector);
  g_autoptr (CallsOrigin) chosen = NULL;
  g_autoptr (GSettings) settings = g_settings_new ("org.gnome.Calls");
  g_autofree char *saved = g_settings_get_string (settings, "preferred-voice-line");
  g_autoptr (GList) calls = calls_manager_get_calls (manager);
  CuiCall *call = calls ? CUI_CALL (calls->data) : NULL;

  if (g_io_channel_read_line (channel, &text, NULL, NULL, NULL) != G_IO_STATUS_NORMAL ||
      text[0] == 'q') {
    g_application_quit (G_APPLICATION (application));
    return G_SOURCE_REMOVE;
  }

  if (selected > 0 && selected <= count)
    chosen = g_list_model_get_item (origins, selected - 1);

  if (text[0] == 's') {
    guint ready = 0;
    for (guint i = 0; i < count; i++) {
      g_autoptr (CallsOrigin) origin = g_list_model_get_item (origins, i);
      if (calls_origin_is_available (origin))
        ready |= 1U << (line (origin) - 1);
    }
    printf ("@state %u %u %d %d %d %u %d %d\n", count, ready, line (chosen),
            adw_switch_row_get_active (preference), *saved != 0, g_list_length (calls),
            call ? (int) cui_call_get_state (call) : -1,
            call ? line (calls_manager_get_origin_by_id (manager,
                          calls_ui_call_data_get_origin_id (CALLS_UI_CALL_DATA (call)))) : 0);
  } else if (text[0] == '1' || text[0] == '2') {
    gboolean found = FALSE;
    for (guint i = 0; i < count; i++) {
      g_autoptr (CallsOrigin) origin = g_list_model_get_item (origins, i);
      if (line (origin) == text[0] - '0') {
        adw_combo_row_set_selected (selector, i + 1);
        found = TRUE;
        break;
      }
    }
    printf ("@select %d\n", found);
  } else if (text[0] == 'p') {
    adw_switch_row_set_active (preference, TRUE);
    puts ("@preference");
  } else if (text[0] == 'r') {
    g_clear_pointer (&remembered, g_free);
    if (chosen)
      remembered = calls_origin_get_id (chosen);
    printf ("@remember %d\n", remembered && g_uuid_string_is_valid (remembered));
  } else if (!private_replay ()) {
    puts ("@blocked");
  } else if (text[0] == 'd') {
    calls_new_call_box_dial (box, "+15555550199");
    puts ("@dial");
  } else if (text[0] == 'a' && call) {
    cui_call_accept (call);
    puts ("@accept");
  } else if (text[0] == 'h' && call) {
    cui_call_hang_up (call);
    puts ("@hang");
  } else if (text[0] == 'b' && remembered) {
    g_action_group_activate_action (G_ACTION_GROUP (application), "dial-tel",
                                    g_variant_new ("(ss)", "+15555550199", remembered));
    puts ("@callback");
  } else {
    puts ("@unknown");
  }
  fflush (stdout);
  return G_SOURCE_CONTINUE;
}

static gboolean
ready (gpointer unused)
{
  GList *windows = gtk_application_get_windows (GTK_APPLICATION (application));
  g_autoptr (GIOChannel) input = g_io_channel_unix_new (0);

  for (GList *l = windows; !box && l; l = l->next)
    box = CALLS_NEW_CALL_BOX (find_widget (l->data));
  if (!box)
    return G_SOURCE_CONTINUE;
  selector = ADW_COMBO_ROW (gtk_widget_get_template_child (GTK_WIDGET (box),
                            CALLS_TYPE_NEW_CALL_BOX, "origin_list"));
  preference = ADW_SWITCH_ROW (gtk_widget_get_template_child (GTK_WIDGET (box),
                                CALLS_TYPE_NEW_CALL_BOX, "voice_default"));
  g_assert_true (ADW_IS_COMBO_ROW (selector) && ADW_IS_SWITCH_ROW (preference));
  g_io_add_watch (input, G_IO_IN | G_IO_HUP, command, NULL);
  puts ("@ready");
  fflush (stdout);
  return G_SOURCE_REMOVE;
}

int
main (int argc, char **argv)
{
  g_autoptr (GSettings) settings = NULL;
  const char *plugins[] = { "mm", NULL };
  char *args[] = { "calls-private", "--gapplication-service", NULL };
  int result;

  if (!private_replay () || g_strcmp0 (g_getenv ("GSETTINGS_BACKEND"), "memory") != 0)
    return 77;

  settings = g_settings_new ("org.gnome.Calls");
  g_settings_set_strv (settings, "autoload-plugins", plugins);
  application = calls_application_new ();
  g_timeout_add (20, ready, NULL);
  result = g_application_run (G_APPLICATION (application), 2, args);
  g_object_unref (application);
  g_free (remembered);
  return result;
}
