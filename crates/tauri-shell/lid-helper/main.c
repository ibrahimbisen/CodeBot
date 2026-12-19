#include <dispatch/dispatch.h>
#include <signal.h>
#include <stdlib.h>
#include <time.h>
#include <xpc/xpc.h>

#define LID_LABEL "app.codebot.desktop.lid"
#ifdef LID_TEST
#include "test/platform.h"
#else
#define LID_LEASE_SECONDS 90.0
#define LID_IDLE_EXIT_SECONDS 60.0
#define LID_SERVICE LID_LABEL
#define LID_CLIENT                                                                                         \
  "identifier \"app.codebot.desktop\" and anchor apple generic and certificate "                           \
  "1[field.1.2.840.113635.100.6.2.6] exists and certificate leaf[field.1.2.840.113635.100.6.1.13] exists " \
  "and certificate leaf[subject.OU] = \"PBF542K4U3\""
#include "platform.h"
#endif
#include "state.h"

enum { REQUEST_ALLOW = 1, REQUEST_PREVENT = 2, REQUEST_REMOVE = 3 };

static lid_state state;
static double idle_since;

static double now_seconds(void) { return (double)clock_gettime_nsec_np(CLOCK_MONOTONIC_RAW) / 1e9; }

static lid_input read_input(void) {
  return (lid_input){
      .now = now_seconds(),
      .on_charger = platform_on_charger(),
      .too_hot = platform_too_hot(),
      .lid_closed = platform_lid_closed(),
      .lid_causes_sleep = platform_lid_causes_sleep(),
      .sleep_blocked = platform_sleep_blocked(),
  };
}

static void update(void) {
  lid_input in = read_input();
  switch (lid_step(&state, &in)) {
  case LID_PREVENT_SLEEP:
    platform_prevent_sleep();
    break;
  case LID_ALLOW_SLEEP:
    platform_allow_sleep();
    break;
  case LID_SLEEP_NOW:
    platform_sleep_now();
    break;
  case LID_NOTHING:
    break;
  }
  if (!lid_idle(&state, &in)) idle_since = in.now;
  else if (in.now - idle_since >= LID_IDLE_EXIT_SECONDS) exit(0);
}

static void answer(xpc_connection_t peer, xpc_object_t message) {
  uint64_t request = xpc_dictionary_get_uint64(message, "request");
  if (request < REQUEST_ALLOW || request > REQUEST_REMOVE) return;
  idle_since = now_seconds();
  state.lease_until = request == REQUEST_PREVENT ? idle_since + LID_LEASE_SECONDS : 0;
  update();
  if (request == REQUEST_REMOVE) {
    platform_allow_sleep();
    platform_remove_files();
  }
  xpc_object_t reply = xpc_dictionary_create_reply(message);
  if (reply) {
    xpc_dictionary_set_bool(reply, "done", true);
    xpc_connection_send_message(peer, reply);
    xpc_release(reply);
  }
  if (request == REQUEST_REMOVE) xpc_connection_send_barrier(peer, ^{ platform_remove_job(); });
}

static void accept_peer(xpc_connection_t peer) {
  xpc_connection_set_target_queue(peer, dispatch_get_main_queue());
  bool checked = xpc_connection_set_peer_code_signing_requirement(peer, LID_CLIENT) == 0;
  xpc_connection_set_event_handler(peer, ^(xpc_object_t event) {
    if (checked && xpc_get_type(event) == XPC_TYPE_DICTIONARY) answer(peer, event);
  });
  xpc_connection_resume(peer);
  if (!checked) xpc_connection_cancel(peer);
}

static void update_on(const char *event) {
  int token;
  notify_register_dispatch(event, &token, dispatch_get_main_queue(), ^(int ignored) {
    (void)ignored;
    update();
  });
}

int main(void) {
  idle_since = now_seconds();
  if (platform_sleep_blocked() && platform_lid_closed()) state.sleep_try_until = idle_since + LID_SLEEP_TRY_SECONDS;
  platform_allow_sleep();

  signal(SIGTERM, SIG_IGN);
  dispatch_source_t stop = dispatch_source_create(DISPATCH_SOURCE_TYPE_SIGNAL, SIGTERM, 0, dispatch_get_main_queue());
  dispatch_source_set_event_handler(stop, ^{
    platform_allow_sleep();
    exit(0);
  });
  dispatch_resume(stop);

  dispatch_source_t timer = dispatch_source_create(DISPATCH_SOURCE_TYPE_TIMER, 0, 0, dispatch_get_main_queue());
  dispatch_source_set_timer(timer, DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC, NSEC_PER_SEC / 2);
  dispatch_source_set_event_handler(timer, ^{ update(); });
  dispatch_resume(timer);

  update_on(PLATFORM_POWER_EVENT);
  update_on(PLATFORM_HEAT_EVENT);

  xpc_connection_t listener =
      xpc_connection_create_mach_service(LID_SERVICE, dispatch_get_main_queue(), XPC_CONNECTION_MACH_SERVICE_LISTENER);
  xpc_connection_set_event_handler(listener, ^(xpc_object_t event) {
    if (xpc_get_type(event) == XPC_TYPE_CONNECTION) accept_peer((xpc_connection_t)event);
  });
  xpc_connection_resume(listener);
  dispatch_main();
}
