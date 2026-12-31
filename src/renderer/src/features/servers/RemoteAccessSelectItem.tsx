import type { RemoteControlAccess } from "@codebot/contracts/ipc";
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

export function RemoteAccessSelectItem<Access extends RemoteControlAccess>(props: {
  labelId: string;
  label: string;
  description: string;
  levels: readonly Access[];
  access: Access;
  disabled: boolean;
  menuMount: HTMLElement | undefined;
  onChange: (access: Access) => void;
}) {
  const { t } = useText();
  const accessName = (access: RemoteControlAccess) => t(ACCESS_LABELS[access]);
  return (
    <Item>
      <ItemContent>
        <ItemTitle id={props.labelId}>{props.label}</ItemTitle>
        <ItemDescription>{props.description}</ItemDescription>
      </ItemContent>
      <ItemActions>
        <Select<Access>
          class="settings-modal-select"
          options={[...props.levels]}
          value={props.access}
          disabled={props.disabled}
          placement="bottom-end"
          onChange={(access) => {
            if (access && access !== props.access) props.onChange(access);
          }}
          itemComponent={(item) => <SelectItem item={item.item}>{accessName(item.item.rawValue)}</SelectItem>}
        >
          <SelectTrigger size="sm" aria-labelledby={props.labelId}>
            <SelectValue<Access>>
              {(select) => {
                const access = select.selectedOption();
                return access ? accessName(access) : "";
              }}
            </SelectValue>
          </SelectTrigger>
          <SelectContent mount={props.menuMount} />
        </Select>
      </ItemActions>
    </Item>
  );
}
