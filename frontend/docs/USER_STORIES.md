# AssistDMS frontend: user stories

These stories describe how the web UI should behave. Where they disagree with
`SPEC.md` or the current code, these stories win (see "Overrides to SPEC.md").
For the original product-level stories, see `SPEC.md` §2.

## Roles

- **Admin**: can change libraries and models, and can create other users.
- **User**: can browse and search documents.
- **No-auth mode**: auth is turned off. Everyone who opens the app acts as the
  admin.

## Overrides to SPEC.md

These stories replace the following SPEC.md assumptions:

| SPEC.md | Replaced by |
|---|---|
| §13.1: the first admin is set up through a CLI or a bootstrap secret, and there are no unauthenticated sessions. | Auth is optional and set up in the UI (US-1, US-3). Without auth, a passwordless admin is created in the background. |
| §13.1: per-library roles (owner/admin, editor, viewer). | Two roles for the whole instance: admin and user. |
| §4.1: sources are a preconfigured mount alias plus a relative subdirectory, never an arbitrary host path. | Admins pick the library root from a server-side file chooser (US-4). |
| §1.1 and §5.5: archives are read-only, and filing is review-only by default, with auto-filing gated by AC-33. | An inbox can rename files and move them into the library automatically (US-4). |
| §13.2: no runtime egress, and models are pre-pulled in a separate setup phase. | Admins pull Ollama models from the UI at runtime (US-1, US-5). |

## US-1: First-run setup

As a person who has just installed AssistDMS, I want a short guided setup so
that I can start using it without editing config files.

The setup is a sequence of steps, each with a **Next** button.

1. **Welcome**
   - A welcome screen briefly explains what AssistDMS does.
2. **System info**
   - Shows the number of CPUs, the amount of RAM, and the GPU, if one is
     detected.
3. **Auth** (optional, strongly encouraged)
   - The user can create an admin with a username and password.
   - The UI makes clear that skipping is not recommended.
   - If the user skips this step, the app runs with no auth. In the
     background an admin user is created with no password, so that auth can be
     turned on later (US-3).
4. **First library** (optional)
   - The user picks the folder that files will be read from (same chooser as
     US-4).
5. **Models**
   - Suggests sane defaults for what this system can run, based on its CPU,
     RAM and GPU.
   - Links to the Ollama model pages.
6. **Done**
   - When setup is complete, the user lands on the main screen (US-2).

## US-2: Main screen

As a user, I want to search and browse my documents from one screen.

### Layout

- The search bar is at the top.
- Filter options are below the search bar, with a view type selector:
  **list**, **grid** or **explore**. Explore is described in a separate
  story.
- To the left of the search bar, a hamburger button toggles a side pane with
  past and saved searches.
- To the right of the search bar, a gear button opens the user profile. For
  admins, or when there is no auth, it also opens system settings (US-3).
- A status bar along the bottom shows:
  - the number of files
  - their total size, in GB or MB
  - scan status
  - model status

### Behaviour

- Clicking the search bar opens a search modal.
  - The modal hides the filter options but leaves the results view visible.
  - The user picks search options in the modal.
  - Pressing Enter runs the search.
- Clicking the status bar opens a modal with more detailed live stats.
- In grid view, each file shows a thumbnail and an icon for its file type
  (PDF, JPG, etc.).
- Clicking a thumbnail opens a viewer modal that shows the file, lets the user
  zoom in and out, and shows its metadata.
- If no library exists, admins are prompted to create one.

## US-3: Settings

As a user, I want to manage my account. As an admin, I also want to manage
users, libraries and models.

### Auth

- If auth is set up, users can change their username and password.
- If auth is not set up, it can be turned on here.
- Once turned on, auth cannot be turned off again.

### Users (auth enabled, admin only)

- Admins can create other users.
- Each user is either an **admin** (can change libraries and models, and can
  create users) or a **user** (can browse documents).

### Libraries (admin only)

- Admins can create, change and delete libraries (US-4).

### Models (admin only)

- Admins can change and load models (US-5).

## US-4: Library setup (admin only)

As an admin, I want to point a library at a folder on the server, and
optionally at an inbox, so that AssistDMS indexes my files and files new
ones for me.

### Library root

- The admin picks the library root with a file chooser that browses
  **server** paths.

### Inbox (optional)

- The admin can pick an inbox folder.
- The scanner picks up files that land in the inbox, then proposes a new
  filename and a location in the library.

Inbox options (`[ ]` = checkbox, `( )` = radio button):

```
[ ] Rename files, based on
      ( ) model proposition
      ( ) pattern

( ) Move to library
( ) Propose moving to library
```

- **Rename files** is optional. When it is checked, the name comes either from
  the model's proposal or from a naming pattern.
- **Move to library** files the document automatically.
- **Propose moving to library** waits for a user to approve the move.

## US-5: Model setup (admin only)

As an admin, I want to choose and download the models AssistDMS uses, and to
see what my system can run.

- Separate fields for the **chat** model, the **embeddings** model and,
  possibly, an **NER** model.
- Each field is free text that matches the `ollama pull` name, for example
  `qwen:1.8b`.
- Links to the Ollama model library.
- Shows which models are already available locally.
- Shows system info (CPU, RAM, GPU), so that admins can see what they can run.
- Shows live download status, with **pause**, **cancel** and **resume**
  buttons.

## US-6: Entity review ("Embeddings setup")

As a user, I want to check and correct what AssistDMS has discovered in my
documents, so that search and filing use correct data.

In SPEC.md terms these are entities, roles and document types, not vector
embeddings.

The user can validate and correct:

- **Companies**: found from logos, company names and NER.
- **People**: found by NER, with their roles (patient, customer, manager,
  family member, etc.).
- **Document types**: bills, invoices, letters, official documents, etc.
- More to be defined.

## Open questions

- **Explore view**: to be described in its own story.
- **No library, regular user**: what does a regular user see on the main
  screen when no library exists?
- **Rename pattern**: what syntax does the naming pattern use, and which
  fields can it reference?
- **Pausing downloads**: Ollama has no pause API. Pause can be built as cancel
  followed by a new pull later, because Ollama resumes partial downloads.
