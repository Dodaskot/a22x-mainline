/* SPDX-License-Identifier: GPL-3.0-or-later
 * Synthetic history writer/reader for test_ui_rollback.py. */
#include "calls-call-record.h"
#include <stdlib.h>

int
main (int argc, char **argv)
{
  g_autoptr (GError) error = NULL;
  g_autofree char *path = NULL;
  GomAdapter *adapter;
  GomRepository *repo;
  GomResourceGroup *rows;
  guint count;

  if (argc != 3 || g_strcmp0 (g_getenv ("A22X_UI_SYNTHETIC"), "1") != 0 ||
      g_strcmp0 (g_getenv ("GSETTINGS_BACKEND"), "keyfile") != 0)
    return 77;
  path = g_build_filename (g_get_user_data_dir (), "records.db", NULL);
  count = atoi (argv[2]);
  adapter = gom_adapter_new ();
  g_assert_true (gom_adapter_open_sync (adapter, path, &error));
  repo = gom_repository_new (adapter);
#ifdef TEST_CURRENT
  g_assert_true (gom_repository_migrate_sync (repo, 3, calls_call_record_migrate, NULL, &error));
#else
  GList *types = g_list_append (NULL, (gpointer) CALLS_TYPE_CALL_RECORD);
  g_assert_true (gom_repository_automatic_migrate_sync (repo, 2, types, &error));
#endif
  g_assert_no_error (error);

  if (g_str_equal (argv[1], "add")) {
    g_autoptr (GDateTime) now = g_date_time_new_from_unix_utc (1000000000 + count);
    g_autoptr (CallsCallRecord) record = g_object_new (CALLS_TYPE_CALL_RECORD,
                                                       "repository", repo, "start", now,
                                                       "target", "TEST", "protocol", "tel",
                                                       "inbound", TRUE,
#ifdef TEST_CURRENT
                                                       "line-id", "opaque", "line-label", "Line B",
#endif
                                                       NULL);
    g_assert_true (gom_resource_save_sync (GOM_RESOURCE (record), &error));
    g_assert_no_error (error);
  }

  rows = gom_repository_find_sync (repo, CALLS_TYPE_CALL_RECORD, NULL, &error);
  g_assert_no_error (error);
  g_assert_cmpuint (gom_resource_group_get_count (rows), ==, count);
  g_assert_true (gom_resource_group_fetch_sync (rows, 0, count, &error));
  g_assert_no_error (error);
  for (guint i = 0; i < count; i++) {
    GomResource *record = gom_resource_group_get_index (rows, i);
    g_autofree char *target = NULL, *protocol = NULL;
    guint id;

    g_object_get (record, "id", &id, "target", &target, "protocol", &protocol, NULL);
    g_assert_cmpstr (target, ==, "TEST");
    g_assert_cmpstr (protocol, ==, "tel");
#ifdef TEST_CURRENT
    g_autofree char *label = NULL;
    g_object_get (record, "line-label", &label, NULL);
    g_assert_cmpstr (label, ==, id == 2 ? "Line B" : NULL);
#endif
  }
  g_object_unref (rows);
  g_assert_true (gom_adapter_close_sync (adapter, &error));
  g_assert_no_error (error);
  g_object_unref (repo);
  g_object_unref (adapter);
  return 0;
}
