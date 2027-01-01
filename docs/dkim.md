# DKIM signatures on outgoing mail

A DKIM signature lets the receiving server check that a message comes from your domain and was not changed on the way. Large
mail providers expect one. Exchange Server, the product you install yourself, cannot sign mail and has no cmdlets for it.
Exchange Online can, and exmail takes over its four cmdlets:

| Cmdlet | What it does |
|---|---|
| `New-DkimSigningConfig` | makes the key for a domain and shows the DNS record to publish |
| `Get-DkimSigningConfig` | shows the configurations and checks their DNS records |
| `Set-DkimSigningConfig` | turns signing on or off and changes the settings |
| `Rotate-DkimSigningConfig` | makes the next key, which takes over four days later |

Until you run them, mail leaves exactly as before. There is nothing to set in `exmail.toml`.

## Set it up

1. **Make the key.** Run the cmdlets as the user the server runs as. The server can keep running.

   ```
   runuser -u exmail -- exmail New-DkimSigningConfig -DomainName example.com -Enabled '$true'
   ```

   The domain must be one of your accepted domains (`Get-AcceptedDomain`). The command shows the DNS record. Nobody can have
   published a key that was made this moment, so the configuration always starts with `Enabled False`, and a warning says so.

2. **Publish the record.** It is a TXT record named `selector1._domainkey.example.com`. A web form usually takes the value in
   one piece. In a zone file, a long value has to be split into strings of at most 255 bytes, each in quotation marks:

   ```
   selector1._domainkey.example.com. 3600 IN TXT ( "v=DKIM1; k=rsa; p=MIIBIjANBgkqh..." "...IDAQAB" )
   ```

   `exmail Get-DkimSigningConfig example.com --fl Selector1PublicKey` prints the value again.

3. **Enable signing.** DNS changes can take a while to be visible; try again when the command does not find the record yet.

   ```
   runuser -u exmail -- exmail Set-DkimSigningConfig example.com -Enabled '$true'
   ```

   The command looks up the record with the DNS servers of `[dns]`. It fails, and changes nothing, when the record is missing,
   belongs to another key, is revoked or exists twice. The running server signs from about three seconds later; it needs no
   restart.

4. **Verify.** Send a message to a mailbox at another provider and open its source: `Authentication-Results` should say
   `dkim=pass` with `d=example.com`.

Every domain that appears in From addresses needs its own configuration. `example.com` does not cover `sub.example.com`; that
name needs a configuration too, and must be accepted, for example by the accepted domain `*.example.com`. An international domain
is written in its `xn--` form; mail with the domain in Unicode in its From is not signed.

## See what is there

`exmail Get-DkimSigningConfig` lists the configurations; with `--fl` it shows all properties. The command asks DNS for the
records each time it runs, for all domains at once, and waits five seconds at most.

| `Status` | Meaning |
|---|---|
| `Valid` | the record of the key that signs is published |
| `CnameMissing` | the record was not found or does not match the key; a warning says what is wrong. The name of the value is that of the cloud, here the TXT record is meant. |
| `NoDKIMKeys` | the store has no usable private key for the selector that signs; see "If a key is missing" |

`Status` is about DNS and does not stop anything: a configuration with `Enabled True` and `CnameMissing` goes on signing, and the
receivers cannot check the signatures. An identity that does not exist lists all configurations, as in the cloud.

## Change the key

```
runuser -u exmail -- exmail Rotate-DkimSigningConfig example.com
```

There are two selectors, `selector1` and `selector2`. One signs; the command makes a new key for the other.

1. Publish the record that the command shows. It has the name of the other selector. If you have changed the key before, a
   record of that name exists: replace its value. Leave the record of the selector that signs as it is.
2. After four days (`RotateOnDate`), counted from the command, the running server looks up the new record. When it finds the right key, it signs with the new
   selector. When it does not, **the old key goes on signing**, the log has an error, and the server tries again every ten minutes.
   `Get-DkimSigningConfig` shows a warning in the meantime.
3. Leave the old record in place for a week or so after the change: messages signed with the old key can still be on their way.
   Then revoke it by publishing it with an empty key, `v=DKIM1; p=`: after that nobody can use a copy of the old key.
   At the change the server removes the old private key from its store, as far as it can (see "The private keys"); the public key
   stays visible in `Get-DkimSigningConfig`.

The four days give DNS caches time to forget an older record of that name. They count from the command, not from the moment you
publish. If you replace a record late, for example on the last day, some receivers can still have the old one in their cache when
the new key starts to sign, and the check fails there until the lifetime (TTL) of the old record has passed. So publish on the
same day.

Wait that week before the next `Rotate-DkimSigningConfig` too, since it reuses the name of the old record. The command is refused
while a change is under way and while signing is not enabled.

```
runuser -u exmail -- exmail Rotate-DkimSigningConfig example.com -Force
```

With `-Force`, a switch that exists only in exmail, the command replaces the key that waits in a change under way: it makes a
new key for the same selector, the four days start again, and you have to replace the record once more. The key before never takes
over, even if its record is still in DNS. Use this when the waiting key was stolen or is missing in the store, when its record is
revoked, or when the clock of the server was wrong at the first command and `RotateOnDate` is far away. It works while signing is
disabled too. When no change is under way, `-Force` starts an ordinary one, also while signing is disabled, where the command is
refused otherwise. For a configuration whose key is missing see "If a key is missing".

The server has to run for the change to happen; if it was down on the day, it catches up when it starts.

## If a private key was stolen

The four days cannot be shortened. Somebody who has the key can sign mail in your name for as long as its record is in DNS, so
the record matters more than the server.

1. `Set-DkimSigningConfig example.com -Enabled '$false'`. Your mail leaves without a signature from now on.
2. Revoke the record of the selector that signed: publish it with an empty key, `v=DKIM1; p=`. Signatures of the stolen key fail as
   soon as the DNS caches have forgotten the old value. Do not publish the stolen key again.
3. `Rotate-DkimSigningConfig example.com -Force`, and publish the record it shows. If a record of that name exists, replace its value.
   The switch does two things here: it lets the command run while signing is disabled, and it replaces a key that was already
   waiting. **If a change of keys was under way at the time of the theft, a single copy of the store or of a backup contains both
   keys**, so the waiting one has to go too. Only when the change was begun after the theft is the waiting key safe; then you can
   leave out this step and keep the earlier date.
4. After `RotateOnDate` the server changes to the new key, also while signing is disabled, but it does not turn signing on. It writes
   a warning to its log, and `Get-DkimSigningConfig` says that the other selector has taken over. Then run
   `Set-DkimSigningConfig example.com -Enabled '$true'`.

Until the new key takes over your mail has no DKIM signature. Make sure that SPF is right (`dns.md`), because a strict DMARC policy
then rests on it alone.

## If a key is missing

When the store has lost the private key of the selector that signs, `Status` is `NoDKIMKeys`, the log has an error for each message,
and mail leaves without a signature. Run `Rotate-DkimSigningConfig example.com -Force`. Nothing can sign at that point, so there is
nothing to wait for: the command makes a new key for the same selector, turns signing off and drops a change under way. If there was
one, remove the DNS record of the other selector, or revoke it with `v=DKIM1; p=`; the command names it. Then
replace the record by the one the command shows and run `Set-DkimSigningConfig example.com -Enabled '$true'`, as at the first setup.
Receivers that have the old record in their cache refuse the new signatures until its lifetime has passed, so wait for that long
before you enable signing.

A private key that is stored but damaged counts as missing for the cmdlets. That is also the case when the stored value can be read
but is no RSA key, or is the key of another record than the one the configuration shows. A server that already had the key in memory
**goes on signing with it until it stops**, because its record is still in DNS; the log says so once. After a restart mail leaves
without a signature, so repair the key before that. A key that you replaced, rotated away or turned off is never used again in this
way.

- When single keys are damaged, everything else goes on. `New-`, `Set-` and `Rotate-DkimSigningConfig` show a warning that names the
  damaged keys and leave them in the store as they are, until `Rotate-DkimSigningConfig -Force` for that domain puts a new key in
  their place. So you can still repair them by hand or from a backup.
- When the whole record of the private keys is damaged, nobody can tell which keys it had. The cmdlets then refuse every change, with
  two exceptions: `Set-DkimSigningConfig -Enabled '$false'`, which does not touch the private keys, and
  `Rotate-DkimSigningConfig -Force`, which **starts a new record with the new key alone and throws the damaged one away**. Try a
  backup first if you have one. After that, run the command for each of the other domains too; the warning names them.

Damaged **settings** of the configurations (`dkim_signing_configs` in the table `dir_meta`) are different: every DKIM cmdlet fails with
an error. A running server goes on with the settings it knows and logs the error once, and after a restart no mail is signed. Nothing
overwrites them; restore them from a backup.

## The private keys

They are in the store (`store.db` and `store.db-wal` in `data_dir`), in a record of their own and not encrypted, and therefore **in
every backup and snapshot of it**. These files are as sensitive as the keys themselves. Whoever can read them, or a backup, can sign
mail for your domains, so protect backups like the server. `data_dir` must not be readable by other users of the machine; the
installers that come with exmail give it the mode `0750`. Check that if you created the directory yourself. After a backup was lost,
change the keys as described above. No cmdlet and no log shows a private key, and there is no command to import or export one.

When a key is removed or replaced, the server overwrites it in the database and empties the write-ahead log (`store.db-wal`). This
does not reach every copy:

- Backups and snapshots from before still have the key.
- The file system and the disk can keep blocks that the files no longer use, and SSDs keep old versions of blocks they rewrote.
- If the server or the command crashes, or the machine loses power, after the change is stored and before the log is emptied, the log
  keeps the old key, and no warning says so. It is emptied when the server next stops normally or the next key is removed.
- If a program is reading the store for a long time at that moment, the log keeps the key until it is emptied later, at the latest
  when the server stops normally. The server writes a warning to its log.
- SQLite can leave a stale copy in an unused part of a page when it moves records around during other work.

So do not count on the deletion. What makes a key worthless is **revoking its DNS record** (`v=DKIM1; p=`), once the mail signed with
it has arrived.

## Differences from Exchange Online

- In the cloud you publish two CNAME records that lead to records of Microsoft, and Microsoft changes the keys behind them. Here
  you publish the TXT records themselves, and again at each rotation. So `Selector1CNAME` and `Selector2CNAME` are empty,
  `Selector1PublicKey` and `Selector2PublicKey` have the values to publish, and `Set-DkimSigningConfig -PublishTxtRecords` does not
  exist.
- Keys have 2048 bits, which is the default and the only size. In the cloud the default is 1024. RFC 8301 asks for at least 2048.
- After the four days the cloud's new key takes over. Here it does so only when its record is published.
- The second key is made by the first `Rotate-DkimSigningConfig`, not by `New-DkimSigningConfig`.
- Status `CnameMissing` is about the TXT record of the selector that signs.
- Microsoft does not publish the texts of the error messages, so these are our own.
- `Rotate-DkimSigningConfig -Force` does not exist in the cloud.
- There is no command to remove a configuration, as in the cloud. Turn it off with `-Enabled '$false'`.
- The cmdlets belong to the management role "Transport Hygiene", which Organization Management and Hygiene Management have. That is a
  choice of exmail. The admin center (`/ecp/`) has no page for DKIM.

## What is signed

A signature says that your domain vouches for the message. So exmail signs only mail that originates here:

| Message | Signed |
|---|---|
| Sent from Outlook, `/owa`, webmail, ActiveSync or EWS | yes |
| Sent by an SMTP client that signed in, with a From address it may use (its own, Send As, Send on Behalf) | yes |
| The same, passed on by a group, contact, forwarding address, rule or moderator | yes |
| Automatic replies, read receipts, messages that an inbox rule forwards, delivery reports | yes |
| Mail from outside that is passed on: forwarding address, inbox rule redirect, group with outside members, contact, relay domain, transport rule, release by a moderator | **no** |
| Journal report, approval request for a moderator | like the message it is about, whose From it carries |
| Sent by an SMTP client that signed in, with somebody else's From address | **no** |
| Sent by an application or device through a relay connector without signing in | **no** |

Mail from outside is not signed even if its From is an address of your domain: anyone can write that, and a signature would
make the forgery look genuine. Signatures that such mail brings along are passed on as they are.

An application that sends without signing in gets no signature for the same reason. Give it a mailbox and let it sign in on port
587, or let it sign its mail itself.

A message is also not signed when it has no From, several From headers or several addresses in From, or when signing is
not enabled for the domain. A message that was in the queue before the update to a version with DKIM goes out unsigned.

## Details

- The signature is made at each transmission, over the bytes the receiver gets. The queue, message tracking and delivery
  reports keep the message without it.
- RSA with SHA-256, `relaxed/relaxed` unless you choose `Simple` with `-HeaderCanonicalization` or `-BodyCanonicalization`
  (`Simple` tolerates no change at all on the way, so there is rarely a reason for it), with a signing time (`t=`), without a body length limit (`l=`) and without an expiry.
- Signed headers. "Sealed" means that a further header of that name, added on the way, breaks the signature. Otherwise somebody
  who received a signed message could send it on with a second Subject on top, and it would still pass.

  | Headers | Signed | Sealed |
  |---|---|---|
  | From, Subject, To, Cc, Reply-To, MIME-Version, Content-Type, Content-Transfer-Encoding, Content-Disposition | always | yes, also when the message has none |
  | Sender, Date, Message-ID, In-Reply-To, References | when present | yes |
  | List-Id, List-Unsubscribe, List-Unsubscribe-Post | when present | no |

- What a signature cannot prevent: the unchanged message can be sent on to anybody, with a Sender added if it had none, or with a
  malformed header such as `Subject :` (a space before the colon) that verifiers do not take for a Subject.
- A mailing list that changes the Subject (`[list] ...`), adds a footer, or sets Reply-To breaks the signature, also when your
  message had no Reply-To. The list's subscribers then see a failed DKIM check for your domain; with a strict DMARC policy such
  mail can be refused. Lists that pass messages on unchanged and only add List- headers keep the signature valid. Most list
  servers avoid the problem by putting the list's own address in From when the sender's domain has a DMARC policy.
- If a signature cannot be made, the server logs an error and sends the message without it.
- A message whose body contains a carriage return without a line feed may fail the check at the receiver. Mail programs do not
  write such messages.
- A smart host that rewrites messages (a disclaimer, a changed subject) breaks the signature. Let that host sign instead.
- Mail with 8-bit text is signed as it is. If a later relay has to convert it to 7 bits, because the next server does not
  support `8BITMIME`, the signature breaks and the receiver sees a failed DKIM check.
