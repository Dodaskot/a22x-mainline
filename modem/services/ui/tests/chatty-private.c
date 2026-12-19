/* SPDX-License-Identifier: GPL-3.0-or-later
 * Client test only. Accept the isolated replay fixture, never a default bus. */
#undef G_DISABLE_ASSERT
#include "chatty-mm-account.c"
#undef G_LOG_DOMAIN
#include "chatty-notification.c"

#define REPLAY "org.a22x.Replay1"
#define CONTROL "/org/a22x/Replay"
#define ALERTS "org.freedesktop.Notifications"
#define RECIPIENT "+15555550199"

static GDBusConnection *bus;
static char *owner;
static guint notifications;
static guint closed;
static char *titles[2];

static void
observe_notice (GDBusConnection *connection, const char *sender, const char *path,
                const char *iface, const char *method, GVariant *input,
                GDBusMethodInvocation *request, gpointer data)
{
  if (g_str_equal (method, "GetCapabilities")) {
    const char *caps[] = {"body", "actions", NULL};

    g_dbus_method_invocation_return_value (request, g_variant_new ("(^as)", caps));
  } else if (g_str_equal (method, "Notify")) {
    g_autoptr(GVariant) hints = g_variant_get_child_value (input, 6);
    const char *body, *category;
    guint replaces;

    g_assert_cmpuint (notifications, <, 2);
    g_variant_get_child (input, 1, "u", &replaces);
    g_assert_cmpuint (replaces, ==, 0);
    g_variant_get_child (input, 3, "s", &titles[notifications]);
    g_variant_get_child (input, 4, "&s", &body);
    g_assert_cmpstr (body, ==, "same");
    g_assert_true (g_variant_lookup (hints, "category", "&s", &category));
    g_assert_cmpstr (category, ==, "x-phosh.sms.received");
    notifications++;
    g_dbus_method_invocation_return_value (request, g_variant_new ("(u)", notifications));
  } else if (g_str_equal (method, "CloseNotification")) {
    guint id;

    g_variant_get (input, "(u)", &id);
    g_assert_true (id == 1 || id == 2);
    g_assert_false (closed & (1u << id));
    closed |= (1u << id);
    g_dbus_method_invocation_return_value (request, NULL);
  } else
    g_assert_not_reached ();
}

static GVariant *
call (const char *dest, const char *path, const char *iface, const char *method, GVariant *input)
{
  g_autoptr(GError) error = NULL;
  GVariant *result;

  result = g_dbus_connection_call_sync (bus, dest, path, iface, method, input, NULL,
                                        G_DBUS_CALL_FLAGS_NO_AUTO_START, 3000, NULL, &error);
  g_assert_no_error (error);
  return result;
}

static GApplication *
start_notices (void)
{
  static const GDBusInterfaceVTable vtable = {.method_call = observe_notice};
  static const char xml[] =
    "<node><interface name='" ALERTS "'>"
    "<method name='GetCapabilities'><arg type='as' direction='out'/></method>"
    "<method name='Notify'>"
    "<arg type='s'/><arg type='u'/><arg type='s'/><arg type='s'/><arg type='s'/>"
    "<arg type='as'/><arg type='a{sv}'/><arg type='i'/><arg type='u' direction='out'/>"
    "</method>"
    "<method name='CloseNotification'><arg type='u'/></method>"
    "</interface></node>";
  g_autoptr(GDBusNodeInfo) node = g_dbus_node_info_new_for_xml (xml, NULL);
  g_autoptr(GError) error = NULL;
  g_autoptr(GVariant) reply = NULL;
  GApplication *app = g_application_new ("org.example.ChattyTest", G_APPLICATION_NON_UNIQUE);
  guint status;

  g_assert_true (g_dbus_connection_register_object (bus, "/org/freedesktop/Notifications",
                                                    node->interfaces[0], &vtable, NULL, NULL, &error) > 0);
  g_assert_no_error (error);
  reply = call ("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
                "RequestName", g_variant_new ("(su)", ALERTS, (guint)4));
  g_variant_get (reply, "(u)", &status);
  g_assert_cmpuint (status, ==, 1);
  g_assert_true (g_application_register (app, NULL, &error));
  g_assert_no_error (error);
  return app;
}

static char *
name_owner (const char *name)
{
  g_autoptr(GVariant) result =
    call ("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
          "GetNameOwner", g_variant_new ("(s)", name));
  char *value;

  g_variant_get (result, "(s)", &value);
  return value;
}

static void
control (const char *method, GVariant *input)
{
  g_autoptr(GVariant) ignored = call (owner, CONTROL, REPLAY, method, input);
}

static void
wait_once (gint64 deadline)
{
  g_assert_true (g_get_monotonic_time () < deadline);
  if (!g_main_context_iteration (NULL, FALSE))
    g_usleep (1000);
}

static GPtrArray *
wait_choices (ChattyMmAccount *self, guint count, gboolean expect_prompt)
{
  gint64 deadline = g_get_monotonic_time () + 4 * G_USEC_PER_SEC;

  for (;;) {
    gboolean ask = FALSE;
    g_autoptr(GPtrArray) choices = chatty_mm_account_routes (self, FALSE, &ask);

    if (choices->len == count && ask == expect_prompt)
      return g_steal_pointer (&choices);
    wait_once (deadline);
  }
}

static GPtrArray *
wait_routes (ChattyMmAccount *self, guint count)
{
  return wait_choices (self, count, TRUE);
}

static ChattyMmRoute *
find_line (GPtrArray *choices, const char *model)
{
  for (guint i = 0; i < choices->len; i++) {
    ChattyMmRoute *line = g_ptr_array_index (choices, i);

    if (g_strcmp0 (mm_modem_get_model (line->device->modem), model) == 0) {
      g_assert_cmpstr (line->owner, ==, owner);
      return line;
    }
  }
  g_assert_not_reached ();
}

static void
set_line (guint8 slot, guint64 generation, const char *state)
{
  control ("SetLine", g_variant_new ("(yts)", slot, generation, state));
}

static ChattyMessage *
outgoing (void)
{
  return chatty_message_new (NULL, "synthetic", "private-uid", time (NULL), CHATTY_MESSAGE_TEXT,
                             CHATTY_DIRECTION_OUT, CHATTY_STATUS_SENDING);
}

static void
check_single (ChattyMmAccount *self)
{
  g_autoptr(GPtrArray) single = wait_choices (self, 1, FALSE);
  g_autoptr(ChattyMessage) msg = outgoing ();
  g_autoptr(GPtrArray) both = NULL;

  {
    g_autoptr(GPtrArray) missing = NULL;

    chatty_settings_set_preferred_sms_line (chatty_settings_get_default (), "unavailable");
    missing = wait_routes (self, 1);
    g_assert_false (chatty_mm_route_preferred (find_line (missing, "Line 1")));
    chatty_mm_account_prefer_sms (self, NULL);
  }
  g_assert_true (chatty_mm_route_bind (self, msg, find_line (single, "Line 1")));
  set_line (2, 14, "roaming");
  both = wait_routes (self, 2);
  g_assert_false (chatty_mm_route_current (self, msg, FALSE));
  chatty_mm_route_finish (msg);
  g_print ("PASS single origin, second origin hotplug invalidates pending composition\n");
}

static void
check_invalidation (ChattyMmAccount *self)
{
  g_autoptr(GPtrArray) initial = wait_routes (self, 2);
  g_autoptr(ChattyMessage) msg = outgoing ();
  ChattyMmRoute *original = find_line (initial, "Line 2");
  g_autoptr(GPtrArray) pin = NULL;
  g_autoptr(GPtrArray) searching = NULL;
  g_autoptr(GPtrArray) restored = NULL;

  chatty_mm_account_prefer_sms (self, original);
  {
    g_autoptr(GPtrArray) preferred = wait_routes (self, 2);
    g_autofree char *stored = chatty_settings_dup_preferred_sms_line (chatty_settings_get_default ());

    g_assert_false (chatty_mm_route_preferred (find_line (preferred, "Line 1")));
    g_assert_true (chatty_mm_route_preferred (find_line (preferred, "Line 2")));
    g_assert_cmpstr (stored, ==, "");
  }
  g_assert_true (chatty_mm_route_bind (self, msg, original));
  g_assert_true (chatty_mm_route_current (self, msg, FALSE));
  set_line (2, 15, "pin");
  pin = wait_routes (self, 1);
  find_line (pin, "Line 1");
  g_assert_false (chatty_mm_route_current (self, msg, FALSE));
  set_line (2, 15, "searching");
  {
    ChattyMmRoute *only = find_line (pin, "Line 1");
    gint64 deadline = g_get_monotonic_time () + 4 * G_USEC_PER_SEC;
    gboolean ready = FALSE;

    while (!ready) {
      GListModel *devices = G_LIST_MODEL (self->device_list);
      for (guint i = 0; i < g_list_model_get_n_items (devices); i++) {
        g_autoptr(ChattyMmDevice) other = g_list_model_get_item (devices, i);
        if (other != only->device &&
            mm_modem_get_state (other->modem) == MM_MODEM_STATE_SEARCHING)
          ready = TRUE;
      }
      if (!ready)
        wait_once (deadline);
    }
  }
  searching = wait_routes (self, 1);
  find_line (searching, "Line 1");
  set_line (2, 15, "roaming");
  restored = wait_routes (self, 2);
  g_assert_cmpstr (find_line (restored, "Line 2")->line_id, !=, original->line_id);
  g_assert_false (chatty_mm_route_preferred (find_line (restored, "Line 2")));
  g_print ("PASS preferred SMS separate from other services, missing SIM prompts, anonymous tag expires\n");
  g_assert_false (chatty_mm_route_current (self, msg, FALSE));
  g_assert_false (chatty_mm_route_bind (self, msg, find_line (restored, "Line 1")));
  chatty_mm_route_finish (msg);
  g_assert_false (chatty_mm_route_bind (self, msg, find_line (restored, "Line 1")));
  g_print ("PASS discovery, PIN invalidation, roaming recovery, no fallback\n");
}

static void
inject (guint8 slot, guint64 generation)
{
  control ("IncomingSms", g_variant_new ("(yttss)", slot, generation, (guint64)1,
                                          RECIPIENT, "same"));
}

static ChattyChat *
check_incoming (ChattyMmAccount *self)
{
  g_autoptr(GPtrArray) choices = wait_routes (self, 2);
  ChattyMmRoute *one = find_line (choices, "Line 1");
  ChattyMmRoute *two = find_line (choices, "Line 2");
  g_autoptr(ChattyNotification) notices = NULL;
  g_autoptr(ChattyMessage) first = NULL;
  g_autoptr(ChattyMessage) second = NULL;
  ChattyNotification *n1, *n2;
  ChattyChat *chat;
  GListModel *messages;
  gint64 deadline = g_get_monotonic_time () + 4 * G_USEC_PER_SEC;

  g_assert_cmpstr (one->line_id, !=, two->line_id);
  g_assert_cmpstr (one->label, !=, two->label);
  inject (1, 8);
  inject (2, 15);
  /* Force the initial List and Added signal to overlap. */
  mm_account_list_messages (one->device);
  mm_account_list_messages (two->device);
  while (!(chat = chatty_mm_account_find_chat (self, RECIPIENT)))
    wait_once (deadline);
  messages = chatty_chat_get_messages (chat);
  while (g_list_model_get_n_items (messages) < 2 || one->device->listing || two->device->listing)
    wait_once (deadline);
  g_assert_cmpuint (g_list_model_get_n_items (messages), ==, 2);
  first = g_list_model_get_item (messages, 0);
  second = g_list_model_get_item (messages, 1);
  g_assert_cmpstr (chatty_message_get_text (first), ==, "same");
  g_assert_cmpstr (chatty_message_get_text (second), ==, "same");
  g_assert_cmpstr (chatty_message_get_sms_line_id (first), !=, chatty_message_get_sms_line_id (second));
  deadline = g_get_monotonic_time () + 8 * G_USEC_PER_SEC;
  while (notifications != 2)
    wait_once (deadline);
  g_assert_cmpstr (titles[0], !=, titles[1]);
  g_assert_true ((g_str_has_prefix (titles[0], one->label) &&
                  g_str_has_prefix (titles[1], two->label)) ||
                 (g_str_has_prefix (titles[1], one->label) &&
                  g_str_has_prefix (titles[0], two->label)));
  g_free (titles[0]);
  g_free (titles[1]);
  notices = chatty_notification_new (chat);
  chatty_notification_show_message (notices, first, "test", 2, TRUE);
  chatty_notification_show_message (notices, second, "test", 2, TRUE);
  g_assert_cmpuint (g_hash_table_size (notices->sms_notices), ==, 2);
  n1 = g_hash_table_lookup (notices->sms_notices, one->line_id);
  n2 = g_hash_table_lookup (notices->sms_notices, two->line_id);
  g_assert_nonnull (n1);
  g_assert_nonnull (n2);
  g_assert_cmpstr (n1->chat_name, !=, n2->chat_name);
  g_assert_cmpuint (n1->timeout_id, >, 0);
  g_assert_cmpuint (n2->timeout_id, >, 0);
  chatty_chat_set_unread_count (chat, 0);
  chatty_notification_withdraw_notification (notices);
  g_assert_cmpuint (g_hash_table_size (notices->sms_notices), ==, 0);
  while (closed != 6)
    wait_once (deadline);
  g_print ("PASS private freedesktop notifications, both line titles and SMS categories, both withdrawals\n");
  g_print ("PASS two identical inbound SMS, separate notice IDs, clear both on read\n");
  return chat;
}

static void
sent (GObject *object, GAsyncResult *result, gpointer data)
{
  g_autoptr(GError) error = NULL;
  gboolean *done = data;

  *done = chatty_chat_send_message_finish (CHATTY_CHAT (object), result, &error);
  g_assert_no_error (error);
  g_assert_true (*done);
}

static void
check_outgoing (ChattyMmAccount *self, ChattyChat *chat)
{
  g_autoptr(GPtrArray) choices = wait_routes (self, 2);
  ChattyMmRoute *line = find_line (choices, "Line 2");
  g_autoptr(ChattyMessage) msg = outgoing ();
  ChattyMmBuddy *buddy = chatty_mm_chat_find_user (CHATTY_MM_CHAT (chat), RECIPIENT);
  gboolean done = FALSE;
  gint64 deadline = g_get_monotonic_time () + 4 * G_USEC_PER_SEC;

  g_assert_nonnull (buddy);
  g_assert_true (chatty_mm_route_bind (self, msg, line));
  control ("SetDefault", g_variant_new ("(sy)", "sms", (guint8)1));
  control ("Expect", g_variant_new ("(ytss)", (guint8)2, (guint64)15, "send", "ok"));
  chatty_chat_send_message_async (chat, msg, sent, &done);
  while (!done)
    wait_once (deadline);
  g_assert_cmpint (chatty_message_get_status (msg), ==, CHATTY_STATUS_SENT);
  g_assert_cmpstr (chatty_message_get_sms_line_id (msg), ==, line->line_id);
  g_assert_false (chatty_mm_route_bind (self, msg, line));
  g_print ("PASS real libmm-glib Create/Send on explicit second origin despite first default\n");
}

static void
check_removal (ChattyMmAccount *self)
{
  g_autoptr(GPtrArray) initial = wait_routes (self, 2);
  g_autoptr(ChattyMessage) msg = outgoing ();
  ChattyMmRoute *line = find_line (initial, "Line 2");
  g_autoptr(GPtrArray) remaining = NULL;
  g_autoptr(GPtrArray) restored = NULL;

  g_assert_true (chatty_mm_route_bind (self, msg, line));
  set_line (2, 16, "absent");
  remaining = wait_routes (self, 1);
  find_line (remaining, "Line 1");
  g_assert_false (chatty_mm_route_current (self, msg, FALSE));
  set_line (2, 17, "home");
  restored = wait_routes (self, 2);
  g_assert_cmpstr (find_line (restored, "Line 2")->line_id, !=, line->line_id);
  g_assert_false (chatty_mm_route_current (self, msg, FALSE));
  chatty_mm_route_finish (msg);
  g_print ("PASS absent SIM, path reuse, no redirect to a remaining or replaced origin\n");
}

static void
check_owner (ChattyMmAccount *self)
{
  g_autoptr(GPtrArray) initial = wait_routes (self, 2);
  g_autoptr(ChattyMessage) msg = outgoing ();
  ChattyMmRoute *line = find_line (initial, "Line 2");
  g_autoptr(GPtrArray) none = NULL;
  g_autoptr(GPtrArray) restored = NULL;
  g_autofree char *previous = g_steal_pointer (&owner);

  g_assert_true (chatty_mm_route_bind (self, msg, line));
  g_print ("RESTART\n");
  fflush (stdout);
  none = wait_routes (self, 0);
  g_assert_false (chatty_mm_route_current (self, msg, FALSE));
  g_print ("RETIRED\n");
  fflush (stdout);
  restored = wait_routes (self, 2);
  owner = name_owner (REPLAY);
  g_assert_cmpstr (owner, !=, previous);
  g_assert_cmpstr (find_line (restored, "Line 2")->line_id, !=, line->line_id);
  g_assert_false (chatty_mm_route_current (self, msg, FALSE));
  chatty_mm_route_finish (msg);
  g_print ("PASS service loss/reacquisition with reused object paths rejects old confirmation\n");
}

int
main (int argc, char **argv)
{
  const char *address = g_getenv ("DBUS_SYSTEM_BUS_ADDRESS");
  g_autoptr(GError) error = NULL;
  g_autofree char *mm_owner = NULL;
  g_autoptr(ChattyMmAccount) account = NULL;
  g_autoptr(GApplication) app = NULL;
  g_autoptr(ChattyHistory) history = NULL;
  ChattyChat *chat;

  if (argc != 2 || !address || !g_str_has_prefix (address, "unix:path=/tmp/a22x-v5-bus-") ||
      !g_str_has_suffix (address, "/bus") || strpbrk (address, ",;") ||
      g_strcmp0 (address, g_getenv ("DBUS_SESSION_BUS_ADDRESS")))
    return 2;
  bus = g_dbus_connection_new_for_address_sync (address, G_DBUS_CONNECTION_FLAGS_AUTHENTICATION_CLIENT |
                                                G_DBUS_CONNECTION_FLAGS_MESSAGE_BUS_CONNECTION,
                                                NULL, NULL, &error);
  g_assert_no_error (error);
  owner = name_owner (REPLAY);
  mm_owner = name_owner (MM_DBUS_SERVICE);
  g_assert_cmpstr (owner, ==, mm_owner);
  control ("Stats", NULL);

  app = start_notices ();
  account = chatty_mm_account_new ();
  history = chatty_history_new ();
  chatty_history_open (history, argv[1], "private.db");
  chatty_mm_account_set_history_db (account, history);
  mm_appeared_cb (bus, MM_DBUS_SERVICE, owner, account);
  check_single (account);
  check_invalidation (account);
  chat = check_incoming (account);
  check_outgoing (account, chat);
  check_removal (account);
  check_owner (account);
  chatty_history_close (history);
  g_clear_handle_id (&account->mm_watch_id, g_bus_unwatch_name);
  mm_vanished_cb (bus, MM_DBUS_SERVICE, account);
  g_clear_object (&bus);
  g_free (owner);
  return 0;
}
