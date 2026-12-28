# Set up Google Drive for Cloud Sync

For the maintainer, or anyone building the launcher themselves. Users do none of
this: they open **Settings → Cloud Sync** and click **Sign in with Google**.

One Google Cloud project serves all users. Its OAuth client is built into the
launcher. Everyone's files stay in their own Google Drive.

## Make the Google project

1. Open the [Google Cloud console](https://console.cloud.google.com/projectcreate)
   and create a project. Do not use Personal mode: only the account that made such
   a project can sign in, and its mode cannot be changed later.
2. Open the [Google Drive API](https://console.cloud.google.com/apis/library/drive.googleapis.com),
   check that the new project is selected at the top, and click **Enable**.
3. Open the [Google Auth Platform](https://console.cloud.google.com/auth/overview)
   and click **Get started**. Enter the app's name and a contact address, and
   choose **External** as the audience. Users can see that address.
4. Under **Data Access**, add the scope `.../auth/drive.appdata` and no other.
   Keep `.../auth/drive.file` as well while launchers up to 1.7.4 are in use.
5. Under **Clients**, create a client of the type **Desktop app**. Keep its client
   ID and client secret. Google shows the secret only once.
6. Under **Audience**, click **Publish app**. While the project is in "Testing",
   only up to 100 listed test users can sign in, and each sign-in ends after 7 days.

`drive.appdata` is a non-sensitive scope, so Google does not require a review. Google
shows the app's name and logo at the sign-in only after its optional brand
verification, which needs a homepage and a privacy policy on a domain you own.

Google changes these pages now and then, so a name may differ a little.

## Give the client to the build

On your computer, add two lines to `src-tauri/.env`, which git ignores:

```
YAMINABE_GOOGLE_CLIENT_ID=...
YAMINABE_GOOGLE_CLIENT_SECRET=...
```

For releases, add two repository secrets with the same names on GitHub, under
**Settings → Secrets and variables → Actions**. A release stops if one is missing,
or if Google does not accept them.

A build stops if only one is set or a value cannot be right. A build without both
works, but its Cloud Sync section says that it is not available.

The ID is not secret: the app holds it as plain text, and on GitHub it can also be a
repository variable instead of a secret. The build masks the client secret, which hides
it from a simple search, not from someone determined to read it out.

## What it costs

Google's standard tier for the Drive API is free. Above its limits, requests are
refused for a moment instead of charged, and the launcher repeats them. All users
share the project's limit of one million units a minute. See
[Google's limits](https://developers.google.com/workspace/drive/api/guides/limits).

## What is stored, and where

- Each user's sign-in is kept in the credential store of their computer, and sent
  only to Google. There is no server of the launcher.
- The launcher's files are in a hidden folder that Google keeps for it. It never sees
  the rest of a Drive. The maintainer cannot see anyone's files.
- **Sign out** deletes the sign-in from that computer only. To end the access
  everywhere, a user removes the launcher in
  [their Google account](https://myaccount.google.com/connections). Google may then
  delete what the launcher keeps there. The instances on the computers stay.

## Problems

| What you see | What to do |
|---|---|
| "Cloud Sync is not available" | Build again with both values set. |
| `access_denied` in the browser | The project is in "Testing". Publish it, or add the account as a test user. |
| "The Google sign-in has ended" every 7 days | The project is in "Testing". Publish it. |
| "Cloud Sync now keeps its files in a hidden part" | The sign-in is from 1.7.4 or older. Sign out and in again. |
| "The launcher's access to Google Drive is turned off" | Enable the Google Drive API for the project, and wait a few minutes. |
| "Google does not accept this version of the launcher" | The client was deleted or its secret changed. Release a version with the new one. |
