#pragma once
#include <CoreFoundation/CoreFoundation.h>
#include <IOKit/IOKitLib.h>
#include <IOKit/ps/IOPowerSources.h>
#include <IOKit/ps/IOPSKeys.h>
#include <libkern/OSThermalNotification.h>
#include <notify.h>
#include <signal.h>
#include <spawn.h>
#include <stdbool.h>
#include <sys/wait.h>
#include <unistd.h>

#define PLATFORM_POWER_EVENT kIOPSNotifyPowerSource
#define PLATFORM_HEAT_EVENT kOSThermalNotificationPressureLevelName

static bool root_domain_flag(CFStringRef key) {
  io_service_t domain = IOServiceGetMatchingService(kIOMainPortDefault, IOServiceMatching("IOPMrootDomain"));
  if (!domain) return false;
  CFTypeRef value = IORegistryEntryCreateCFProperty(domain, key, kCFAllocatorDefault, 0);
  IOObjectRelease(domain);
  bool on = value && CFGetTypeID(value) == CFBooleanGetTypeID() && CFBooleanGetValue(value);
  if (value) CFRelease(value);
  return on;
}

static bool platform_on_charger(void) {
  CFTypeRef info = IOPSCopyPowerSourcesInfo();
  if (!info) return false;
  CFStringRef source = IOPSGetProvidingPowerSourceType(info);
  bool charger = source && CFEqual(source, CFSTR(kIOPMACPowerKey));
  CFRelease(info);
  return charger;
}

static bool platform_too_hot(void) {
  static int token = NOTIFY_TOKEN_INVALID;
  uint64_t level = 0;
  if (token == NOTIFY_TOKEN_INVALID &&
      notify_register_check(kOSThermalNotificationPressureLevelName, &token) != NOTIFY_STATUS_OK) {
    token = NOTIFY_TOKEN_INVALID;
    return true;
  }
  if (notify_get_state(token, &level) != NOTIFY_STATUS_OK) return true;
  return level >= kOSThermalPressureLevelHeavy;
}

static bool platform_lid_closed(void) { return root_domain_flag(CFSTR("AppleClamshellState")); }
static bool platform_lid_causes_sleep(void) { return root_domain_flag(CFSTR("AppleClamshellCausesSleep")); }
static bool platform_sleep_blocked(void) { return root_domain_flag(CFSTR("SleepDisabled")); }

static void run_and_wait(const char *program, char *const arguments[]) {
  char *const environment[] = {NULL};
  pid_t pid;
  if (posix_spawn(&pid, program, NULL, NULL, arguments, environment) != 0) return;
  for (int i = 0; i < 100; i++) {
    if (waitpid(pid, NULL, WNOHANG) != 0) return;
    usleep(50000);
  }
  kill(pid, SIGKILL);
  waitpid(pid, NULL, 0);
}

static void platform_prevent_sleep(void) {
  run_and_wait("/usr/bin/pmset", (char *const[]){"pmset", "-a", "disablesleep", "1", NULL});
}
static void platform_allow_sleep(void) {
  run_and_wait("/usr/bin/pmset", (char *const[]){"pmset", "-a", "disablesleep", "0", NULL});
}
static void platform_sleep_now(void) { run_and_wait("/usr/bin/pmset", (char *const[]){"pmset", "sleepnow", NULL}); }

static void platform_remove_files(void) {
  unlink("/Library/LaunchDaemons/" LID_LABEL ".plist");
  unlink("/Library/PrivilegedHelperTools/" LID_LABEL);
}
static void platform_remove_job(void) {
  char *const environment[] = {NULL};
  pid_t pid;
  posix_spawn(&pid, "/bin/launchctl", NULL, NULL,
              (char *const[]){"launchctl", "bootout", "system/" LID_LABEL, NULL}, environment);
}
