#pragma once
#include <stdbool.h>

#define LID_SLEEP_TRY_SECONDS 30.0

typedef struct {
  double lease_until;
  double sleep_try_until;
  bool heat_latched;
} lid_state;

typedef struct {
  double now;
  bool on_charger;
  bool too_hot;
  bool lid_closed;
  bool lid_causes_sleep;
  bool sleep_blocked;
} lid_input;

typedef enum { LID_NOTHING, LID_PREVENT_SLEEP, LID_ALLOW_SLEEP, LID_SLEEP_NOW } lid_action;

static inline bool lid_wanted(const lid_state *state, const lid_input *in) {
  return in->now < state->lease_until && in->on_charger && !in->too_hot && !state->heat_latched;
}

static inline lid_action lid_step(lid_state *state, const lid_input *in) {
  if (in->too_hot) state->heat_latched = true;
  else if (!in->lid_closed) state->heat_latched = false;

  bool wanted = lid_wanted(state, in);
  if (wanted) {
    state->sleep_try_until = 0;
    return in->sleep_blocked ? LID_NOTHING : LID_PREVENT_SLEEP;
  }
  if (in->sleep_blocked) {
    state->sleep_try_until = in->lid_closed ? in->now + LID_SLEEP_TRY_SECONDS : 0;
    return LID_ALLOW_SLEEP;
  }
  if (!in->lid_closed || in->now >= state->sleep_try_until) {
    state->sleep_try_until = 0;
    return LID_NOTHING;
  }
  if (!in->lid_causes_sleep) return LID_NOTHING;
  state->sleep_try_until = 0;
  return LID_SLEEP_NOW;
}

static inline bool lid_idle(const lid_state *state, const lid_input *in) {
  return in->now >= state->lease_until && !in->sleep_blocked && state->sleep_try_until == 0;
}
