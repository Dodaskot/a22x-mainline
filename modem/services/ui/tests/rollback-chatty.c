/* SPDX-License-Identifier: GPL-3.0-or-later
 * Synthetic history writer/reader for test_ui_rollback.py.
 * As in the upstream history test, include the actual history implementation. */
#include "chatty-history.c"
#include <stdlib.h>

static GPtrArray *rows;

static void
read_done (GObject *object, GAsyncResult *res, gpointer data)
{
  g_autoptr (GError) error = NULL;
  rows = chatty_history_get_messages_finish (CHATTY_HISTORY (object), res, &error);
  g_assert_no_error (error);
  g_main_loop_quit (data);
}

int
main (int argc, char **argv)
{
  g_autoptr (ChattyHistory) history = NULL;
  g_autoptr (ChattyChat) chat = NULL;
  g_autoptr (GMainLoop) loop = NULL;
  guint count;

  if (argc != 3 || g_strcmp0 (g_getenv ("A22X_UI_SYNTHETIC"), "1") != 0 ||
      g_strcmp0 (g_getenv ("GSETTINGS_BACKEND"), "keyfile") != 0)
    return 77;
  count = atoi (argv[2]);
  history = chatty_history_new ();
  chat = chatty_chat_new ("SMS", "TestSender", TRUE);
  g_object_set (chat, "protocols", CHATTY_PROTOCOL_MMS_SMS, NULL);
  chatty_history_open (history, g_get_user_data_dir (), "history.db");

  if (g_str_equal (argv[1], "add")) {
    g_autofree char *uid = g_uuid_string_random ();
    g_autoptr (ChattyMessage) msg = NULL;
#ifdef TEST_CURRENT
    g_autofree char *tag = NULL;
#endif
    msg = chatty_message_new (NULL, "synthetic", uid, 1000000000 + count,
                              CHATTY_MESSAGE_TEXT, CHATTY_DIRECTION_IN, 0);
#ifdef TEST_CURRENT
    tag = chatty_history_sms_line_id (history, "radio", "subscription b", 1);
    g_assert_true (chatty_message_set_sms_line (msg, tag, "Line B"));
#endif
    g_assert_true (chatty_history_add_message (history, chat, msg));
  }

  loop = g_main_loop_new (NULL, FALSE);
  chatty_history_get_messages_async (history, chat, NULL, 10, read_done, loop);
  g_main_loop_run (loop);
  g_assert_nonnull (rows);
  g_assert_cmpuint (rows->len, ==, count);
  for (guint i = 0; i < count; i++) {
    ChattyMessage *msg = rows->pdata[i];
    g_assert_cmpstr (chatty_message_get_text (msg), ==, "synthetic");
#ifdef TEST_CURRENT
    g_assert_cmpstr (chatty_message_get_sms_line_label (msg), ==, i == 1 ? "Line B" : NULL);
#endif
  }
  g_clear_pointer (&rows, g_ptr_array_unref);
  chatty_history_close (history);
  return 0;
}
