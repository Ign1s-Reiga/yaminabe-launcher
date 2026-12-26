# Connect your Google Drive

Yaminabe Launcher has no server and no shared Google account. You make a small,
free Google Cloud project of your own, and the launcher uses that. It takes a few
minutes, once.

Switch the sync on in an instance's Settings tab, or for all instances in the
launcher's settings. The launcher then downloads a newer version before each
launch, and uploads what changed after the game ends. **Sync now** does both at
any time.

## Set it up

Use the Google account whose Drive you want to use for every step.

1. Open [Google's Personal mode setup](https://console.cloud.google.com/auth/overview/personal).
2. Create a new Personal mode project, or take the one Google suggests.
3. As the application type, choose **Desktop app**. Leave the option about an
   AI-powered agent off.
4. Read Google's terms, accept them if you agree, and click **Continue**.
5. In the dialog **OAuth client created**, click **Download JSON** before you close
   it. Google shows the secret only this once.
6. Open the [Google Drive API](https://console.cloud.google.com/apis/library/drive.googleapis.com),
   check that your new project is selected at the top, and click **Enable**.
7. In the launcher, open **Settings → Cloud Sync**, click **Import credentials
   file** and pick the downloaded file.
8. Click **Sign in with Google** and allow the access in your browser.

The launcher then shows your account and how full your Drive is.

Google changes these pages now and then, so a name may differ a little.

### On a second computer

Import the same file there and sign in with the same account. Keep the file
somewhere safe, such as a password manager, and delete it from your Downloads.

## Why Personal mode

- Only the Google account that made the project can use it.
- Google asks for no review and shows no "unverified app" warning.
- The sign-in does not end after 7 days, as it does for a project in "Testing".

You cannot change a Personal mode project to another mode later, and the other
way round. For something else, make another project.

## Without Personal mode

If Google does not offer Personal mode for your account:

1. Open the [Google Auth Platform](https://console.cloud.google.com/auth/overview),
   click **Get started**, and choose **External** as the audience.
2. Under **Data Access**, add the scope `.../auth/drive.file`.
3. Under **Clients**, create a client of the type **Desktop app** and download its
   JSON file.
4. Under **Audience**, click **Publish app**. While the project is in "Testing",
   only the test users you add can sign in, and each sign-in ends after 7 days.
5. Go on with step 6 above.

## What it costs

Google lists normal use of the Drive API as free. The quota belongs to your own
project, so nobody else's use counts against it. Files count towards your own
Drive storage. See [Google's limits](https://developers.google.com/workspace/drive/api/guides/limits).

## What is stored, and where

- Your client ID, client secret and sign-in are kept in the credential store of
  your computer. On Windows that is the Credential Manager. They are not written
  to the launcher's settings or its log.
- They are sent only to Google. There is no server of the launcher.
- The launcher asks for `drive.file`, which covers only files it made itself.

**Sign out** and **Remove credentials** delete them from this computer only. To end
the access everywhere, remove the project's app in
[your Google account](https://myaccount.google.com/connections), or delete the
project.

## Problems

| What you see | What to do |
|---|---|
| `client_user_mismatch` in the browser | Sign in with the account that made the project. |
| `access_denied` in the browser | Add your account as a test user, or publish the app (only without Personal mode). |
| "The Google Drive API is not turned on" | Do step 6 for the right project, and wait a few minutes. |
| "This file is not for a desktop app" | Make a client of the type **Desktop app** and import its file. |
| "Google does not accept your credentials" | The client was deleted or its secret changed. Remove the credentials and import a new file. Google deletes clients that are not used for six months. |
| "The Google sign-in has ended" | Sign in again. If it happens every 7 days, the project is in "Testing". |
