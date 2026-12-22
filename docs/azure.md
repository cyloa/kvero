# The Azure view

The Azure view lists what the Azure CLI (`az`) is signed in to: its tenants and subscriptions, their
App Insights resources and Log Analytics workspaces, and their Azure SQL servers and managed
instances with their databases. Each of these opens as a connection, without a profile in
`connections.toml`. Kvero reads names and addresses through Azure Resource Graph and nothing
else, and it changes nothing in Azure.

- [Showing the view](#showing-the-view)
- [Setting it up](#setting-it-up)
- [The tree](#the-tree)
- [Listing and refreshing](#listing-and-refreshing)
- [Settings from the tree](#settings-from-the-tree)
- [MCP](#mcp)
- [Saving as a connection](#saving-as-a-connection)
- [When something is missing](#when-something-is-missing)

## Showing the view

The activity bar left of the sidebar switches its upper part between **Connections** and
**Azure**. Clicking the view that is already up folds the sidebar away; another click brings it
back. `Ctrl+B` does the same, and `Ctrl+Shift+B` and `Ctrl+Shift+M` show Connections and Azure
with the keyboard in the sidebar. The session keeps which view is up, whether the sidebar is
folded, which rows of the tree are open, and how the tree is grouped.

Without Azure, untick **Show the Azure view** in the settings (`Ctrl+,`), or set `view = false`
under `[azure]` in `settings.toml`. This also hides the activity bar, as Connections is then the only
view. `Ctrl+,` still opens the settings, and `Shift+F1` the key overview.

## Setting it up

On the first visit the view says what it lists and offers **Use the Azure CLI**. Until you click
it, Kvero never runs `az` for the view. The click writes an `[azure.global]` table into
`connections.toml` (see [Configuration](configuration.md#the-azure-view-azure)) and lists at
once. If `connections.toml` is in a synced folder, the setup and every setting below follow it to
your other machines, as profiles do.

The view uses the `az` that Azure SQL's `entra-cli` logins use (`cli` under `[azure]` in
`settings.toml`, **Azure CLI** in the settings, or `az` on `PATH`). Sign in with `az login` in a
terminal; **Copy `az login`** in the header's menu copies the command, as does the button the view
shows while nobody is signed in. That menu opens with the three dots at the right of the **AZURE**
header, or with a right-click on it.

## The tree

- A tenant level is shown on top only when the listing spans more than one tenant.
- Under each subscription, by kind: **App Insights**, **SQL servers**, **SQL managed instances**,
  and **Log Analytics workspaces** once the header's menu shows them. Each heading shows only
  when it has rows. **Group by resource group** in the header's menu puts the subscription's
  resource groups there instead, with every kind under them.
- A SQL server holds its databases; one with none listed has no row. A managed instance holds its
  databases and also opens on its own, on the whole instance.
- Every level starts folded. Opening one shows what the last listing found under it.
- Type on a row to filter: the field under the header matches the name, the server, the resource
  group, the subscription and the tenant, and shows each match with the rows above it. The best
  match is selected, so `Enter` opens it. `Ctrl+V` pastes into the field; `Esc` or its **✕**
  empties it.
- The header, the field and the part about the current tab stay in place while a long tree
  scrolls between them.
- Names that do not fit leave out the start they share with the row beside them
  ("…billing-prod"). A row's tooltip starts with the whole name, a database's with its server's
  address.

A resource or database row opens as a connection row does: `Enter` or `Ctrl` with a double click
in the current tab, `Ctrl+Enter` or a double click in a new tab, or the two buttons under the
pointer. The row shows its environment's dot, filled while a tab has a session on it, and the marks
of the tabs that use it. On SQL rows, marks tell what the listing knows before a connect; rest the
pointer on a mark for what it means:

| Mark | Meaning |
| --- | --- |
| Pause | A serverless database that was paused when it was listed. The first connect wakes it, which can take a minute |
| Lock | No public access: the server is reached only from its own network, or through an SSH host set on it |
| Delegated | A subscription delegated from another tenant (Azure Lighthouse). Its databases log in with a token of their own tenant |
| Check | A profile in `connections.toml` names this resource already; the row opens the profile. The other marks still tell what the listing knows of it |

A row that the last listing no longer had is greyed, and its tooltip says since when. It is
dropped once it has been missing for a week and from two complete listings, unless a tab, a closed
tab you can still reopen, or a pin uses it.

The switcher (`Ctrl+P`) offers the listed resources and databases with the profiles, and matches
them by their tenant, subscription, resource group and server too.

## Listing and refreshing

A listing runs `az account list` and Resource Graph queries for each subscription. Its result is
kept in Kvero's state folder (`azure/global.json`, private to you), so the view and its
connections are there at the next start before anything is asked again.

- While the view shows, it lists again by itself when the listing is older than `refresh_after`
  minutes (60 by default; `0` lists by hand only).
- Opening a subscription or server whose rows are older than that asks for them alone.
- **Refresh** in the header, or in a row's menu, lists everything again, or that subscription or
  server alone.
- The header says how old the list is: the age of its oldest part. While a listing runs it says
  "listing…", and the Refresh button stops it. What came so far is kept, and so is what was
  listed before.

## Settings from the tree

Right-click a row for its menu. Besides Open, Refresh, Hide and the Copy items (the ID, on SQL rows
the server's address, and the resource ID) it sets what the rows under it inherit:

- **Environment ▸** and **MCP ▸** on a tenant, a subscription, a server and a resource; on the
  view as a whole from the header's menu ("for everything listed", "for the whole account").
- **Go through SSH host ▸** and **Script before connecting ▸** on a subscription, a server and a
  SQL database. They apply to SQL only; App Insights and workspaces are reached over HTTPS.
- **Hide** leaves a tenant, subscription, server or resource out of the tree, the switcher and
  MCP, with everything under it. The header's menu lists what is hidden under **Hidden**:
  **Show …** brings it back, also when nothing else is left in the view.

An item with a **▸** opens a second menu in its place. Its **Inherit** says what the row gets
without a setting of its own, and from where. `Esc` or `Left` goes back.

A row takes the closest setting: its own, its server's, its subscription's, its tenant's, the
view's. Its tooltip says each setting and where it comes from ("Environment: dev, from Contoso
Prod"). The menus write the `[azure.global]` tables of `connections.toml`, which stay editable by
hand; see [Configuration](configuration.md#the-azure-view-azure).

The settings of a server or database are kept with the tenant it was listed in, and apply only
to a server listed in that tenant. A deleted server's name can be taken by someone else, and its
settings must not follow the name to their server.

A pre-connect script set on a subscription or server asks once for every database under it: the
question names where it was set, and the answer holds there (see [`scripts.md`](scripts.md)).

## MCP

Nothing listed is open to MCP clients until you open it. Subscription, server and resource names
are often customer names.

- **MCP ▸** on a row opens it and everything under it at that level. A resource or subscription
  created later under an open subscription takes its level.
- **MCP for the whole account** holds for the tenants that had a subscription listed when you set
  it. A tenant that appears later (a guest invitation adds one to `az` without you doing anything
  in Kvero) starts closed, and its tooltip says so, until you set it or the account's level again.
- A managed instance is one connection to MCP. A session there can read the instance's other
  databases, so its level is set on the instance. Its databases show the instance's level, and
  their MCP ▸ sets the instance's.
- Every MCP run on a listed SQL database asks you, on `dev` and `staging` too: Kvero signs in to it with
  Microsoft Entra ID, and what such a login may do through its groups cannot be established (see
  [`mcp.md`](mcp.md#execution-and-data-isolation)). Its card warns of that, and there are no grants.
  Where the account can write, as the server's Entra admin can, runs are refused. For grants, save
  the database as a profile with a SQL login that can only read. App Insights resources and Log
  Analytics workspaces can have grants.
- Only what the last listing vouches for is open: not a greyed row, not a subscription whose
  listing failed or that `az` no longer lists, nothing while `az` is signed out, nothing hidden.
- `list_connections` shows a listed resource by its name, made unique when two share one. A name
  that comes to stand for another resource (after a listing, or a rename) is refused until the
  client lists again.
- Grants follow the environment as on profiles. A grant ends when the connection's account,
  target or an SSH host it goes through changes under it, as when `az` signs in as someone else;
  the request card says so.

See [`mcp.md`](mcp.md) for the levels and the approval cards.

## Saving as a connection

**Save as connection…** on a resource, database or managed instance opens the connection form
filled from it, with the environment, MCP level, SSH host and script in effect. Nothing is saved until **Save**.
The profile gets an id of its own, so tabs already open on the listed resource stay on it, and
history, pins and recent connections stay with the listed resource. Once no tab or pin uses the
listed one, its history opens on the profile.

From then on the resource shows once, as the profile, marked with a check. The view's settings do
not apply to it, as the profile has its own: the row's menu has **Edit the connection…** in their
place. The listed connection is closed to MCP, so a client never sees one resource under two
names. This also holds for a profile you wrote yourself that names the same App Insights resource,
workspace, database or managed instance.

The form does not show the subscription that the profile asks `az` by (`subscription` in the
file). If you type another tenant or account, or choose another Azure cloud, the form leaves the
subscription out, and the profile signs in by the tenant.

## When something is missing

- **`az` not found:** install the Azure CLI, or set its path under **Azure CLI** in the settings
  (`Ctrl+,`). Kvero asks once before it runs the program named there.
- **Not signed in:** run `az login` in a terminal, then Refresh.
- **A tenant or subscription with a warning:** its listing failed, and the tooltip has the
  message. Where the tenant asks you to sign in again (multi-factor authentication, Conditional
  Access), **Copy sign-in command** in the row's menu copies the `az login --tenant …` to run.
  Other failures, such as a missing right or no answer from Azure, do not go away by signing in.
  The rows from the last listing stay, greyed and closed to MCP.
- **A subscription granted since your last sign-in:** the view lists what `az` knew when you
  signed in. Run `az login` again. Kvero does not run `az account list --refresh`, which
  rewrites the Azure CLI's own files.
- **A resource created a moment ago:** Resource Graph shows a new resource within about a minute.
- **"The list was cut":** a subscription holds more than Kvero reads at once. The filter finds
  within what was read.
