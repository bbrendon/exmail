# Searching your mail

How to find a message in Outlook for Windows, in Outlook on the web (`/owa/`) and in the webmail (`/mail/`).

## The short version

1. Click the search box at the top and type a word you remember: a name, a word of the subject, a word of the text.
2. Too many results? Add another word. A message has to contain **all** the words.
3. Still too many? Say where the word is: `from:anna invoice`.

## Search in Outlook for Windows

1. Click the search box at the very top of the window (or press **Ctrl+E**).
2. Choose where to look in the box to its left:

   | Choice | Looks in |
   |---|---|
   | **Current mailbox** | your whole mailbox, old mail included. **The best choice when you are not sure.** |
   | Current folder | the folder that is open |
   | Subfolders | that folder and the ones below it |
   | All Outlook items | only what is stored on this PC, see "Older mail" |

3. Type and press **Enter**.
4. The **Search** tab that opens has buttons that write the search words below for you: From, Subject, Has Attachments,
   Unread, Categorized, Important.
   **Do not use the Flagged button**: it finds nothing on the server, on Microsoft's Exchange either. Type `isflagged:yes`
   instead.
5. **Include Deleted Items** on that tab decides whether Deleted Items is searched too.

Junk Email is not part of a mailbox search. To search it, open the folder and choose Current folder.

### Older mail

Outlook usually keeps only the newer part of your mail on the PC (normally the last 12 months). Older messages are on the
server.

- **Current mailbox**, **Current folder** and **Subfolders** search on the server and find old mail too. Outlook has to be
  connected: the bottom of the window says **Connected to: Microsoft Exchange**.
- **All Outlook items** searches the PC. Click **Find more on the server** below the results to get older messages. This
  shows at most 250 messages.

## How words are matched

- **All words have to be there**, in any order: `invoice march`.
- **The beginning of a word is enough**: `inv` finds *invoice*. The middle or end is not: `voice` does not find *invoice*.
- **Capitals do not matter.**
- **Quotes keep words together**: `"project plan"` finds the two words next to each other.
- Subject, sender, recipients, text and the names of attached files are searched. **What is written inside an attached file
  is not.**

## Narrow it down

Write the keyword, a colon and the word, with no space before the colon. "Outlook" is Outlook for Windows, "Webmail" is
`/mail/`. Outlook on the web (`/owa/`) does not know these keywords: it only looks for the word after the colon. Use its
filters beside the results instead.

| Type | Finds | Outlook | Webmail |
|---|---|:-:|:-:|
| `from:anna` | sent by Anna (name or address) | yes | yes |
| `to:anna` | sent to Anna | yes | yes |
| `cc:anna` | Anna in the Cc line | yes | yes |
| `subject:invoice` | the word in the subject | yes | yes |
| `subject:"project plan"` | the phrase in the subject | yes | yes |
| `body:invoice` | the word in the text | yes | no |
| `hasattachments:yes` | with an attached file | yes | yes |
| `attachment:report` | an attached file with this name | yes | no |
| `isread:no` | unread | yes | yes |
| `isflagged:yes` | flagged | yes | yes |
| `importance:high` | marked as important | yes | no |
| `category:red` | with a category; the webmail needs its full name | yes | yes |

### By date

| Type | Finds | Outlook | Webmail |
|---|---|:-:|:-:|
| `received:12/15/2026` | that day | yes | yes |
| `received>=12/1/2026` | from that day on | yes | yes |
| `received<12/1/2026` | before that day | yes | yes |
| `received:12/1/2026..12/15/2026` | between the two days | yes | no |
| `received:today`, `received:yesterday` | that day | yes | no |
| `received:"this week"`, `received:"this month"`, `received:"last month"` | that period | yes | no |

`received:"last week"` does not work, on Exchange either. Use two dates.

### Combine (Outlook for Windows)

`AND`, `OR` and `NOT` have to be in capitals.

| Type | Finds |
|---|---|
| `invoice OR receipt` | either word |
| `invoice NOT draft` or `invoice -draft` | the first word without the second |
| `(invoice OR receipt) from:anna` | either word, from Anna |
| `from:anna from:peter` | from Anna or from Peter |

### Examples

- Anna's messages with a file since December: `from:anna hasattachments:yes received>=12/1/2026`
- An unread message about a quote: `quote isread:no`
- A PDF whose name starts with "contract": `attachment:contract`

## When you do not find it

1. **Type less.** One sure word is better than four; `from:anna` alone shows everything from Anna.
2. **Check where you are searching.** Choose Current mailbox. "Current folder" finds nothing that is in another folder, and
   "All Outlook items" leaves out old mail.
3. **Look in Deleted Items and Junk Email**, see above.
4. **In Outlook, check the connection** (bottom of the window). Without it older messages are missing.
5. **Try the webmail or Outlook on the web.** They always search on the server. If the message shows up there but not in
   Outlook, tell your administrator: what you typed, which of the choices next to the search box was set, and roughly how
   old the message is.
