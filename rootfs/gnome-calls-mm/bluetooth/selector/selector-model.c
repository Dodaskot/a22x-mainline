/* SPDX-License-Identifier: GPL-3.0-or-later
 * Local GTK model for the call list, driven by libcall-ui's own dummy calls.
 * No modem objects are created. The two libcallaudio operations are local stubs.
 */
#include "calls-call-selector-item.h"
#include "dummy-call.h"
#include <libcallaudio.h>
#include <string.h>

static gboolean baseline;
static guint requests;
static CuiDummyCall *target;
static gboolean requested;

/* Linked only into this test program. */
gboolean
call_audio_is_inited (void)
{
  return TRUE;
}

gboolean
call_audio_select_mode_async (CallAudioMode mode, CallAudioCallback cb, gpointer data)
{
  return TRUE;
}

static double
fixture_time (CuiCall *call)
{
  return 0.0;
}

static void
request (GSimpleAction *action, GVariant *arg, CuiDummyCall *call)
{
  target = call;
  requested = g_variant_get_boolean (arg);
  requests++;
}

static GtkWidget *
widget_for (gpointer item, gpointer unused)
{
  return GTK_WIDGET (g_object_ref (item));
}

typedef struct {
  CuiDummyCall *call;
  CuiCallDisplay *display;
  CallsCallSelectorItem *item;
  GtkLabel *status;
  GtkToggleButton *hold;
  GSimpleAction *action;
} Line;

static void
create (Line *line, GListStore *calls, CuiCallState state)
{
  line->call = cui_dummy_call_new ();
  /* The upstream fixture has no running call timer. */
  CUI_CALL_GET_IFACE (line->call)->get_active_time = fixture_time;
  cui_dummy_call_set_id (line->call, "");
  cui_dummy_call_set_display_name (line->call, "Anonymous");
  cui_dummy_call_set_state (line->call, state);
  line->action = g_simple_action_new ("set-held", G_VARIANT_TYPE_BOOLEAN);
  g_simple_action_set_enabled (line->action, FALSE);
  g_signal_connect (line->action, "activate", G_CALLBACK (request), line->call);
  g_object_set_data (G_OBJECT (line->call), "calls-set-held", line->action);
  line->display = g_object_ref_sink (cui_call_display_new (CUI_CALL (line->call)));
  line->item = g_object_ref_sink (calls_call_selector_item_new (line->display));
  g_list_store_append (calls, line->item);
  line->status = GTK_LABEL (gtk_widget_get_template_child (GTK_WIDGET (line->item),
                             CALLS_TYPE_CALL_SELECTOR_ITEM, "status"));
  line->hold = GTK_TOGGLE_BUTTON (gtk_widget_get_template_child (GTK_WIDGET (line->display),
                                   CUI_TYPE_CALL_DISPLAY, "hold"));
  g_assert_true (GTK_IS_LABEL (line->status));
  g_assert_true (GTK_IS_TOGGLE_BUTTON (line->hold));
  g_assert_cmpstr (gtk_label_get_text (line->status), ==, cui_call_state_to_string (state));
}

static void
destroy (Line *line)
{
  g_clear_object (&line->item);
  g_clear_object (&line->display);
  g_clear_object (&line->action);
  g_clear_object (&line->call);
}

static void
check (Line *line, CuiCallState expected, gboolean changed)
{
  const char *label = gtk_label_get_text (line->status);
  g_assert_cmpint (cui_call_get_state (CUI_CALL (line->call)), ==, expected);
  g_assert_cmpstr (label, ==, cui_call_state_to_string (
                   changed && baseline ? CUI_CALL_STATE_UNKNOWN : expected));
  g_assert_true (calls_call_selector_item_get_display (line->item) == line->display);
  g_assert_true (cui_call_display_get_call (line->display) == CUI_CALL (line->call));
}

static void
row (GtkFlowBox *list, int pos, Line *line)
{
  GtkFlowBoxChild *child = gtk_flow_box_get_child_at_index (list, pos);
  g_assert_true (gtk_flow_box_child_get_child (child) == GTK_WIDGET (line->item));
  g_assert_true (gtk_widget_get_mapped (GTK_WIDGET (line->status)));
}

int
main (int argc, char **argv)
{
  GtkWindow *window;
  GtkFlowBox *list;
  GListStore *calls;
  Line a, b;
  guint i;

  g_assert_cmpint (argc, ==, 2);
  baseline = strcmp (argv[1], "d16") == 0;
  g_assert_true (baseline || strcmp (argv[1], "selector") == 0);
  adw_init ();
  cui_init (FALSE);
  window = GTK_WINDOW (gtk_window_new ());
  list = GTK_FLOW_BOX (gtk_flow_box_new ());
  gtk_window_set_default_size (window, 360, 240);
  gtk_window_set_child (window, GTK_WIDGET (list));
  calls = g_list_store_new (CALLS_TYPE_CALL_SELECTOR_ITEM);
  gtk_flow_box_bind_model (list, G_LIST_MODEL (calls), widget_for, NULL, NULL);
  create (&a, calls, CUI_CALL_STATE_ACTIVE);
  create (&b, calls, CUI_CALL_STATE_INCOMING);
  gtk_window_present (window);
  for (i = 0; i < 100; i++)
    g_main_context_iteration (NULL, FALSE);
  row (list, 0, &a);
  row (list, 1, &b);
  check (&a, CUI_CALL_STATE_ACTIVE, FALSE);
  check (&b, CUI_CALL_STATE_INCOMING, FALSE);
  g_assert_false (gtk_widget_is_sensitive (GTK_WIDGET (a.hold)));
  g_assert_false (gtk_widget_is_sensitive (GTK_WIDGET (b.hold)));
  cui_dummy_call_set_state (a.call, CUI_CALL_STATE_HELD);
  cui_call_accept (CUI_CALL (b.call));
  g_simple_action_set_enabled (a.action, TRUE);
  g_simple_action_set_enabled (b.action, TRUE);
  check (&a, CUI_CALL_STATE_HELD, TRUE);
  check (&b, CUI_CALL_STATE_ACTIVE, TRUE);
  g_assert_cmpuint (requests, ==, 0);
  g_assert_true (gtk_widget_is_sensitive (GTK_WIDGET (b.hold)));
  gtk_toggle_button_set_active (b.hold, TRUE);
  g_assert_true (requests == 1 && requested && target == b.call);
  check (&b, CUI_CALL_STATE_ACTIVE, TRUE);
  g_assert_false (gtk_toggle_button_get_active (b.hold));
  cui_dummy_call_set_state (b.call, CUI_CALL_STATE_HELD);
  cui_dummy_call_set_state (a.call, CUI_CALL_STATE_ACTIVE);
  check (&a, CUI_CALL_STATE_ACTIVE, TRUE);
  check (&b, CUI_CALL_STATE_HELD, TRUE);
  gtk_toggle_button_set_active (b.hold, FALSE);
  g_assert_true (requests == 2 && !requested && target == b.call);
  check (&b, CUI_CALL_STATE_HELD, TRUE);
  cui_call_hang_up (CUI_CALL (b.call));
  check (&b, CUI_CALL_STATE_DISCONNECTED, TRUE);
  g_list_store_remove (calls, 1);
  row (list, 0, &a);
  g_assert_null (gtk_flow_box_get_child_at_index (list, 1));
  g_assert_cmpuint (requests, ==, 2);
  g_list_store_remove_all (calls);
  gtk_window_destroy (window);
  g_clear_object (&calls);
  destroy (&b);
  destroy (&a);
  cui_uninit ();
  g_print ("%s two anonymous rows, accepted, held, swapped, ended, survivor, 2 explicit intents\n",
           baseline ? "D16 Unknown reproduced" : "0009 state labels correct");
  return 0;
}
