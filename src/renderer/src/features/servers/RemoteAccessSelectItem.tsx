import { REMOTE_CONTROL_ACCESS_LEVELS, type RemoteControlAccess } from "@codebot/contracts/ipc";
import type { AppTextKey } from "@codebot/i18n";
import {
  Item,
  ItemActions,
  ItemContent,
  ItemDescription,
  ItemTitle,
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@codebot/ui";
import { useText } from "@codebot/ui/text";

const ACCESS_LABELS = {
  owner: "server.desktop.accessOwner",
  admins: "server.desktop.accessAdmins",
  members: "server.desktop.accessMembers",
} as const satisfies Record<RemoteControlAccess, AppTextKey>;

export function RemoteAccessSelectItem(props: {
  labelId: string;
  label: string;
  description: string;
  access: RemoteControlAccess;
  disabled: boolean;
  menuMount: HTMLElement | undefined;
  onChange: (access: RemoteControlAccess) => void;
}) {
  const { t } = useText();
  return (
    <Item>
      <ItemContent>
        <ItemTitle id={props.labelId}>{props.label}</ItemTitle>
        <ItemDescription>{props.description}</ItemDescription>
      </ItemContent>
      <ItemActions>
        <Select<RemoteControlAccess>
          class="settings-modal-select"
          options={[...REMOTE_CONTROL_ACCESS_LEVELS]}
          value={props.access}
          disabled={props.disabled}
          placement="bottom-end"
          onChange={(access) => {
            if (access && access !== props.access) props.onChange(access);
          }}
          itemComponent={(item) => <SelectItem item={item.item}>{t(ACCESS_LABELS[item.item.rawValue])}</SelectItem>}
        >
          <SelectTrigger size="sm" aria-labelledby={props.labelId}>
            <SelectValue<RemoteControlAccess>>
              {(select) => {
                const access = select.selectedOption();
                return access ? t(ACCESS_LABELS[access]) : "";
              }}
            </SelectValue>
          </SelectTrigger>
          <SelectContent mount={props.menuMount} />
        </Select>
      </ItemActions>
    </Item>
  );
}
