#pragma once
#include <fcntl.h>
#include <notify.h>
#include <stdbool.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

#define LID_LEASE_SECONDS 6.0
#define LID_IDLE_EXIT_SECONDS 60.0
#define LID_SERVICE "app.codebot.test.lid"
#define LID_CLIENT                                                                \
  "identifier \"app.codebot.test.client\" and anchor apple generic and "          \
  "certificate leaf[subject.OU] = \"PBF542K4U3\""
#define PLATFORM_POWER_EVENT "app.codebot.test.power"
#define PLATFORM_HEAT_EVENT "app.codebot.test.heat"

static const char *test_path(const char *name) {
  static char path[1024];
  snprintf(path, sizeof path, "%s/%s", getenv("LID_TEST_DIR"), name);
  return path;
}
static bool test_flag(const char *name) { return access(test_path(name), F_OK) == 0; }
static void test_log(const char *line) {
  FILE *log = fopen(test_path("log"), "a");
  if (!log) return;
  fprintf(log, "%s\n", line);
  fclose(log);
}

static bool platform_on_charger(void) { return test_flag("charger"); }
static bool platform_too_hot(void) { return test_flag("hot"); }
static bool platform_lid_closed(void) { return test_flag("closed"); }
static bool platform_lid_causes_sleep(void) { return test_flag("causes"); }
static bool platform_sleep_blocked(void) { return test_flag("blocked"); }
static void platform_prevent_sleep(void) {
  close(open(test_path("blocked"), O_CREAT | O_WRONLY, 0600));
  test_log("prevent");
}
static void platform_allow_sleep(void) {
  if (unlink(test_path("blocked")) == 0) test_log("allow");
}
static void platform_sleep_now(void) { test_log("sleep"); }
static void platform_remove_files(void) { test_log("remove-files"); }
static void platform_remove_job(void) { test_log("remove-job"); }
