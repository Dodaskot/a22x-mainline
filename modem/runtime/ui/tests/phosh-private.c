/* SPDX-License-Identifier: GPL-3.0-or-later
 * Headless reader for a private synthetic session. */
#include "call.h"
#include "call-notification.h"
#include "wwan/phosh-wwan-mm.h"
#include <gtk/gtk.h>
#include <handy.h>
#include <stdio.h>
#include <string.h>

static GMainLoop *loop;
static PhoshWWanMM *wwan;

static gboolean
command (GIOChannel   *channel,
         GIOCondition  condition,
         gpointer      unused)
{
  g_autofree char *text = NULL;

  if (g_io_channel_read_line (channel, &text, NULL, NULL, NULL) != G_IO_STATUS_NORMAL ||
      text[0] == 'q') {
    g_main_loop_quit (loop);
    return G_SOURCE_REMOVE;
  }

  if (text[0] == 's') {
    guint n = phosh_wwan_mm_get_n_extra_modems (wwan);
    printf ("@wwan %u", n);
    for (guint i = 0; i <= n; i++) {
      const char *tech = NULL, *operator = NULL;
      guint quality = 0;
      gboolean roaming = FALSE;
      PhoshWWanMMExtraState state = phosh_wwan_mm_get_line (wwan, i, &quality, &tech, &operator, &roaming);
      printf (" %d:%u:%d:%s", state, quality, roaming, tech ?: "-");
    }
    puts ("");
  } else if (g_str_has_prefix (text, "l /org/gnome/Calls/")) {
    g_autoptr (GError) error = NULL;
    const char *path = g_strstrip (text + 2);
    g_autoptr (PhoshDBusCallsCall) proxy =
      phosh_dbus_calls_call_proxy_new_for_bus_sync (G_BUS_TYPE_SESSION,
        G_DBUS_PROXY_FLAGS_DO_NOT_AUTO_START, "org.gnome.Calls", path, NULL, &error);
    g_autoptr (PhoshCall) call = NULL;
    g_autoptr (PhoshCallNotification) notification = NULL;
    g_autofree char *label = NULL;
    GtkLabel *detail;

    g_assert_no_error (error);
    call = phosh_call_new (proxy);
    notification = g_object_ref_sink (phosh_call_notification_new (call));
    detail = GTK_LABEL (gtk_widget_get_template_child (GTK_WIDGET (notification),
                         PHOSH_TYPE_CALL_NOTIFICATION, "caller_detail"));
    g_assert_true (GTK_IS_LABEL (detail));
    g_object_get (call, "origin-label", &label, NULL);
    g_assert_true (label && g_str_has_prefix (gtk_label_get_text (detail), label));
    g_assert_true (gtk_widget_get_visible (GTK_WIDGET (detail)));
    printf ("@line %s\n", label);
    gtk_widget_destroy (GTK_WIDGET (notification));
  } else {
    puts ("@unknown");
  }
  fflush (stdout);
  return G_SOURCE_CONTINUE;
}

int
main (int argc, char **argv)
{
  const char *address = g_getenv ("DBUS_SYSTEM_BUS_ADDRESS");
  g_autoptr (GIOChannel) input = NULL;

  if (!address || !g_str_has_prefix (address, "unix:path=/tmp/a22x-v5-bus-") ||
      !g_str_has_suffix (address, "/bus") || strpbrk (address, ";,%") ||
      g_strcmp0 (address, g_getenv ("DBUS_SESSION_BUS_ADDRESS")) != 0 ||
      g_strcmp0 (g_getenv ("GSETTINGS_BACKEND"), "memory") != 0)
    return 77;

  gtk_init (&argc, &argv);
  hdy_init ();
  loop = g_main_loop_new (NULL, FALSE);
  wwan = phosh_wwan_mm_new ();
  input = g_io_channel_unix_new (0);
  g_io_add_watch (input, G_IO_IN | G_IO_HUP, command, NULL);
  puts ("@ready");
  fflush (stdout);
  g_main_loop_run (loop);
  g_clear_object (&wwan);
  g_main_loop_unref (loop);
  return 0;
}
