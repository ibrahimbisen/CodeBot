#include <stdio.h>

#include "../state.h"

static int failures;
static void expect(const char *what, int got, int wanted) {
  if (got == wanted) return;
  failures++;
  fprintf(stderr, "FAIL %s: got %d, want %d\n", what, got, wanted);
}

static lid_input awake_at(double now) {
  return (lid_input){.now = now, .on_charger = true, .lid_closed = true, .lid_causes_sleep = true, .sleep_blocked = true};
}

int main(void) {
  lid_input in = awake_at(0);
  lid_state state = {0};
  in.sleep_blocked = false;
  expect("no lease", lid_step(&state, &in), LID_NOTHING);
  expect("idle without a lease", lid_idle(&state, &in), true);

  state = (lid_state){.lease_until = 90};
  expect("a lease on the charger", lid_step(&state, &in), LID_PREVENT_SLEEP);
  expect("not idle with a lease", lid_idle(&state, &in), false);
  in = awake_at(10);
  expect("blocked already", lid_step(&state, &in), LID_NOTHING);

  in.on_charger = false;
  expect("unplugged", lid_step(&state, &in), LID_ALLOW_SLEEP);
  expect("unplugged and the flag did not change", lid_step(&state, &in), LID_ALLOW_SLEEP);
  in.sleep_blocked = false;
  expect("unplugged with the lid closed", lid_step(&state, &in), LID_SLEEP_NOW);
  expect("asks for sleep one time", lid_step(&state, &in), LID_NOTHING);
  in.on_charger = true;
  expect("plugged in again", lid_step(&state, &in), LID_PREVENT_SLEEP);

  in = awake_at(91);
  expect("the app is silent", lid_step(&state, &in), LID_ALLOW_SLEEP);
  in.sleep_blocked = false;
  expect("silent with the lid closed", lid_step(&state, &in), LID_SLEEP_NOW);

  state = (lid_state){.lease_until = 200};
  in = awake_at(100);
  in.lid_closed = false;
  in.on_charger = false;
  expect("unplugged with the lid open", lid_step(&state, &in), LID_ALLOW_SLEEP);
  in.sleep_blocked = false;
  expect("no sleep with the lid open", lid_step(&state, &in), LID_NOTHING);

  state = (lid_state){.lease_until = 200};
  in = awake_at(100);
  in.too_hot = true;
  expect("too hot", lid_step(&state, &in), LID_ALLOW_SLEEP);
  in.sleep_blocked = false;
  expect("too hot with the lid closed", lid_step(&state, &in), LID_SLEEP_NOW);
  in.too_hot = false;
  expect("cooler with the lid still closed", lid_step(&state, &in), LID_NOTHING);
  in.lid_closed = false;
  expect("cooler with the lid open", lid_step(&state, &in), LID_PREVENT_SLEEP);

  state = (lid_state){0};
  in = awake_at(100);
  in.lid_causes_sleep = false;
  expect("an external display", lid_step(&state, &in), LID_ALLOW_SLEEP);
  in.sleep_blocked = false;
  expect("an external display keeps the Mac awake", lid_step(&state, &in), LID_NOTHING);
  in.now = 131;
  expect("the sleep request ends", lid_step(&state, &in), LID_NOTHING);
  in.lid_causes_sleep = true;
  expect("no late sleep", lid_step(&state, &in), LID_NOTHING);
  expect("idle at the end", lid_idle(&state, &in), true);

  if (failures == 0) puts("state: all checks passed");
  return failures != 0;
}
