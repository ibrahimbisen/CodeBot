import type { AvatarHue } from "@codebot/contracts/ipc";
import { avatarHueSwatch } from "@codebot/ui/bloub-avatar";
import type { JSX } from "@solidjs/web";
import { For, Show } from "solid-js";

const MAX_FACES = 4;

/** How the faces sit on a ring around the round icon, in percent of the logo box. */
interface Ring {
  /** Diameter of the icon. */
  icon: number;
  /** Diameter of each face. */
  face: number;
  /** How far each face tucks behind the icon, so that it touches the icon's edge. */
  tuck: number;
  /** Angle of each face in degrees: 0 is right, -90 is up. The faces are evenly spaced. */
  angles: readonly number[];
  /** Moves the icon and the faces down, to centre a ring that has one face at the top. */
  shift?: number;
}

const RINGS: readonly Ring[] = [
  { icon: 60, face: 40, tuck: 8, angles: [-45] },
  { icon: 58, face: 36, tuck: 7, angles: [-45, 135] },
  { icon: 52, face: 32, tuck: 5, angles: [-90, 30, 150], shift: 6 },
  { icon: 54, face: 32, tuck: 4, angles: [-45, 45, 135, 225] },
];

function ringFor(count: number): Ring | undefined {
  return RINGS[Math.min(count, RINGS.length) - 1];
}

function spotOf(ring: Ring, angle: number): { x: number; y: number } {
  const distance = ring.icon / 2 + ring.face / 2 - ring.tuck;
  const radians = (angle * Math.PI) / 180;
  return { x: 50 + distance * Math.cos(radians), y: 50 + (ring.shift ?? 0) + distance * Math.sin(radians) };
}

interface ChannelLogoProps<T extends { key: string }> {
  hue: AvatarHue;
  tile: JSX.Element;
  faces: readonly T[];
  layout?: "row" | "cluster" | undefined;
  renderFace: (face: T) => JSX.Element;
  corner?: JSX.Element | undefined;
}

/** The chat logo: a round icon in front, and a ring of the members' faces around it. */
export function ChannelLogoFaces<T extends { key: string }>(props: ChannelLogoProps<T>) {
  const shown = () => props.faces.slice(0, MAX_FACES);
  const ring = () => ringFor(shown().length);
  return (
    <span
      class={["channel-avatar", "channel-logo", { "channel-logo-cluster": props.layout === "cluster" }]}
      data-faces={shown().length}
      style={{
        "--channel-picture-hue": avatarHueSwatch(props.hue),
        "--icon": ring()?.icon ?? 100,
        "--iy": `${50 + (ring()?.shift ?? 0)}%`,
      }}
      aria-hidden="true"
    >
      <For each={shown()} keyed={(face) => face.key}>
        {(face, index) => {
          const spot = () => {
            const current = ring();
            const angle = current?.angles[index()];
            return current && angle !== undefined ? spotOf(current, angle) : { x: 50, y: 50 };
          };
          return (
            <span
              class="channel-logo-face"
              data-slot={index()}
              style={{
                "--sx": `${spot().x}%`,
                "--sy": `${spot().y}%`,
                "--sd": ring()?.face ?? 40,
              }}
            >
              {props.renderFace(face())}
            </span>
          );
        }}
      </For>
      <span class="channel-logo-tile">{props.tile}</span>
      <Show when={props.corner}>{(corner) => <span class="channel-logo-host">{corner()}</span>}</Show>
    </span>
  );
}
