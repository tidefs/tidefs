(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool Arith.PeanoNat NArith.
Import ListNotations.

Section Retirement.
Context {Key Root : Type}.
Variable reaches : Root -> Key -> bool.

Definition held (pins : list Root) (key : Key) : bool :=
  existsb (fun root => reaches root key) pins.

Inductive decision := Retain | Park | Delete.

(* Durable catalog reachability takes precedence, as releasing that root can
   nominate the key again. A transient pin is different: park without consuming
   the key. A restart loses process-local handles but not the durable cursor. *)
Definition step (catalog : Key -> bool) (pins : list Root) (key : Key) :=
  if catalog key then Retain else if held pins key then Park else Delete.

Definition tail_after_step catalog pins (plan : list Key) : list Key :=
  match plan with
  | [] => []
  | key :: rest => match step catalog pins key with
                   | Park => plan
                   | _ => rest
                   end
  end.

Theorem deleting_excludes_every_root catalog pins key :
  step catalog pins key = Delete ->
  catalog key = false /\ forall root, In root pins -> reaches root key = false.
Proof.
  unfold step. destruct (catalog key); try discriminate.
  destruct (held pins key) eqn:H; try discriminate.
  intros _. split; [reflexivity|]. intros root Pin.
  destruct (reaches root key) eqn:R; [|reflexivity].
  assert (held pins key = true).
  { apply existsb_exists. now exists root. }
  congruence.
Qed.

Theorem parked_key_remains_owned catalog pins key rest root :
  catalog key = false -> In root pins -> reaches root key = true ->
  tail_after_step catalog pins (key :: rest) = key :: rest.
Proof.
  intros C Pin R. simpl. unfold step. rewrite C.
  assert (held pins key = true).
  { apply existsb_exists. now exists root. }
  now rewrite H.
Qed.

Theorem last_pin_closed_allows_retry catalog key :
  catalog key = false -> step catalog [] key = Delete.
Proof. intro C. unfold step. now rewrite C. Qed.

(* An idle turn is not permission to spend an outstanding foreground claim.
   A partial protection scan or lost authority authorizes no deletion. *)
Definition idle_step (ready funded complete : bool) catalog pins key :=
  if ready && funded && complete then step catalog pins key else Park.

Theorem idle_delete_needs_clean_exact_authority ready funded complete catalog pins key :
  idle_step ready funded complete catalog pins key = Delete ->
  ready = true /\ funded = true /\ complete = true /\
  catalog key = false /\ forall root, In root pins -> reaches root key = false.
Proof.
  unfold idle_step. destruct ready, funded, complete; simpl; try discriminate.
  intros D. repeat split; try reflexivity;
    now apply deleting_excludes_every_root in D.
Qed.

Theorem idle_after_claim_settles catalog key :
  catalog key = false ->
  idle_step true false true catalog [] key = Park /\
  idle_step true true true catalog [] key = Delete.
Proof. intro C. split; [reflexivity | now apply last_pin_closed_allows_retry]. Qed.

(* The handle's own pin switches only if publication returned success. The
   caller holds exclusive authority during publication and pin advancement. *)
Definition pin_after_flush (committed : bool) (old new : Root) : Root :=
  if committed then new else old.

Theorem failed_flush_keeps_pin old new : pin_after_flush false old new = old.
Proof. reflexivity. Qed.

Theorem successful_flush_advances_pin old new : pin_after_flush true old new = new.
Proof. reflexivity. Qed.
End Retirement.

Section IdlePlanSelection.
Context {Cursor : Type}.
Variable eligible : Cursor -> bool.

(* The selected root bounds this list. Consult only cursor metadata until
   choosing the first completed cursor or one whose body fits the idle budget.
   None is a no-op; a skipped cursor still owns all of its outstanding keys. *)
Fixpoint select (cursors : list Cursor) : option (list Cursor * Cursor * list Cursor) :=
  match cursors with
  | [] => None
  | cursor :: rest =>
      if eligible cursor then Some ([], cursor, rest)
      else match select rest with
           | Some (before, chosen, after) => Some (cursor :: before, chosen, after)
           | None => None
           end
  end.

Theorem select_reaches_first_eligible before chosen after :
  Forall (fun cursor => eligible cursor = false) before ->
  eligible chosen = true ->
  select (before ++ chosen :: after) = Some (before, chosen, after).
Proof.
  intros Skipped Ready. induction Skipped; simpl; [now rewrite Ready|].
  now rewrite H, IHSkipped.
Qed.

Theorem selected_plan_is_eligible cursors before chosen after :
  select cursors = Some (before, chosen, after) ->
  cursors = before ++ chosen :: after /\ eligible chosen = true.
Proof.
  revert before chosen after. induction cursors as [|c cursors IH];
    intros before chosen after Selection; simpl in Selection; [discriminate|].
  destruct (eligible c) eqn:E.
  - inversion Selection; subst. now split.
  - destruct (select cursors) as [[[prefix cursor] suffix]|] eqn:Found;
      try discriminate.
    inversion Selection; subst. specialize (IH _ _ _ eq_refl) as [Split Ready].
    simpl. now rewrite <- Split.
Qed.

(* With successful publication, replace only the chosen cursor by its bounded
   successor, or remove it when completed. This does not retire any key from
   an ineligible plan on its own authority. Key checks still use idle_step. *)
Definition update (cursors : list Cursor) (replacement : list Cursor) : list Cursor :=
  match select cursors with
  | Some (before, _, after) => before ++ replacement ++ after
  | None => cursors
  end.

Theorem idle_update_preserves_deferred_plans before chosen after replacement :
  Forall (fun cursor => eligible cursor = false) before ->
  eligible chosen = true ->
  update (before ++ chosen :: after) replacement = before ++ replacement ++ after.
Proof.
  intros Skipped Ready. unfold update.
  now rewrite select_reaches_first_eligible.
Qed.
End IdlePlanSelection.

Section IdlePlanBudget.
Context {Cursor : Type}.
Variable cost : Cursor -> nat.
Variable can_advance : Cursor -> bool.

(* Charge a whole authenticated plan read, even when its first key parks.
   Skipping an ineligible plan costs nothing and changes no cursor. A
   completed plan can advance cleanup without a body read (cost zero). *)
Fixpoint first_progress (budget : nat) (cursors : list Cursor)
    : option Cursor * nat :=
  match cursors with
  | [] => (None, budget)
  | cursor :: rest =>
      if Nat.leb (cost cursor) budget then
        let left := budget - cost cursor in
        if can_advance cursor then (Some cursor, left)
        else first_progress left rest
      else first_progress budget rest
  end.

Theorem first_progress_never_exceeds_budget cursors budget chosen left :
  first_progress budget cursors = (chosen, left) -> left <= budget.
Proof.
  revert budget chosen left. induction cursors as [|c cursors IH];
    intros budget chosen left Result; simpl in Result.
  - now inversion Result.
  - destruct (Nat.leb (cost c) budget).
    + assert (Bound : budget - cost c <= budget) by apply Nat.le_sub_l.
      destruct (can_advance c).
      * now inversion Result; subst.
      * apply (Nat.le_trans _ _ _ (IH _ _ _ Result) Bound).
    + now apply IH in Result.
Qed.

Theorem parked_plan_allows_next_if_funded budget parked next rest :
  Nat.leb (cost parked) budget = true -> can_advance parked = false ->
  Nat.leb (cost next) (budget - cost parked) = true -> can_advance next = true ->
  first_progress budget (parked :: next :: rest) =
  (Some next, budget - cost parked - cost next).
Proof. simpl. intros A B C D. now rewrite A, B, C, D. Qed.
End IdlePlanBudget.

(* The owner projects one selected root, without consulting the candidate
   bodies, the last attempt, or the physical allocator. A completed plan (its
   count equals its next index) remains visible until cursor removal selects. *)
Definition release_debt (cursors : list (nat * nat)) : nat * nat :=
  (length cursors, fold_right (fun '(count, next) rest => count - next + rest) 0 cursors).

Theorem unselected_release_does_not_change_debt selected staged published :
  published = false ->
  release_debt (if published then staged else selected) = release_debt selected.
Proof. now intros ->. Qed.

Theorem completed_release_is_visible_until_removed count :
  release_debt [(count, count)] = (1, 0) /\ release_debt [] = (0, 0).
Proof. unfold release_debt. simpl. rewrite Nat.sub_diag. auto. Qed.

Section BoundedReleasePublication.
Context {Key : Type}.

(* Each split takes exactly one bounded prefix. Instantiating fuel with the
   input length suffices; the Rust slice iterator terminates at the same end. *)
Fixpoint release_chunks (fuel width : nat) (keys : list Key) : list (list Key) :=
  match fuel, keys with
  | S remaining, _ :: _ =>
      firstn (S width) keys :: release_chunks remaining width (skipn (S width) keys)
  | _, _ => []
  end.

Theorem release_chunks_preserve_candidates fuel width keys :
  length keys <= fuel -> concat (release_chunks fuel width keys) = keys.
Proof.
  revert keys. induction fuel as [|fuel IH]; intros [|k ks] Enough; simpl in *; try reflexivity.
  - now inversion Enough.
  - rewrite IH.
    + exact (firstn_skipn (S width) (k :: ks)).
    + rewrite length_skipn. apply Nat.le_trans with (m := length ks).
      * apply Nat.le_sub_l.
      * now apply Nat.succ_le_mono in Enough.
Qed.

Theorem release_chunks_fit_scan fuel width keys :
  Forall (fun plan => length plan <= S width) (release_chunks fuel width keys).
Proof.
  revert keys. induction fuel as [|fuel IH]; intros [|k ks].
  - constructor.
  - constructor.
  - constructor.
  - change (Forall (fun plan => length plan <= S width)
      (firstn (S width) (k :: ks) :: release_chunks fuel width (skipn (S width) (k :: ks)))).
    constructor.
    + rewrite length_firstn. apply Nat.le_min_l.
    + apply IH.
Qed.

(* A prepared subset of dependencies cannot authorize a subset of cursor rows. *)
Definition release_selection (published : bool) (old plans : list (list Key)) :=
  if published then old ++ plans else old.

Theorem split_release_selects_all_or_none old plans published :
  release_selection published old plans = old \/
  release_selection published old plans = old ++ plans.
Proof. now destruct published; [right | left]. Qed.
End BoundedReleasePublication.
Print Assumptions release_chunks_preserve_candidates.
Print Assumptions release_chunks_fit_scan.
Print Assumptions split_release_selects_all_or_none.

From Stdlib Require Import Strings.String.

(* Named raw omission is a two-part check. The semantic owner walks the
   selected graph (including snapshot targets), the live pins and durable
   cursor plans. The exclusive raw owner checks the published ancestry and
   reopens the configured pack path when consuming nonempty nominations.
   Completeness of these observations and custody until selection are
   premises, not consequences of the decision below. *)
Definition named_raw_candidate historical protected := historical && negb protected.
Inductive path_requirement := HasNominations | HasConfiguredPacks.
Definition path_requirements := [HasNominations; HasConfiguredPacks].
Definition named_raw_needs_path nominated configured :=
  forallb (fun req => match req with
              | HasNominations => nominated
              | HasConfiguredPacks => configured
              end) path_requirements.
Definition named_raw_admit nominated configured path_ok :=
  negb (named_raw_needs_path nominated configured) || path_ok.

Theorem named_omission_requires_membership_and_custody historical selected held cursor configured path_ok :
  named_raw_candidate historical (selected || held || cursor) = true ->
  named_raw_admit true configured path_ok = true ->
  historical = true /\ selected = false /\ held = false /\ cursor = false /\
  (configured = true -> path_ok = true).
Proof. destruct historical, selected, held, cursor, configured, path_ok; cbn; intuition discriminate. Qed.

Theorem replaced_path_blocks_named_omission : named_raw_admit true true false = false.
Proof. reflexivity. Qed.

Theorem no_pack_does_not_require_a_path nominated observed :
  named_raw_admit nominated false observed = true.
Proof. destruct nominated; reflexivity. Qed.

(* The iterator already restricts candidates to historical.keys; the first
   Rust rule is the remaining filter. The other rule controls a fallible
   path observation, not an already-computed boolean or an I/O retry. *)
Definition keep_named_candidate protected := named_raw_candidate true protected.
Theorem named_filter_exact protected : keep_named_candidate protected = negb protected.
Proof. reflexivity. Qed.
Redirect "named-raw-candidate" Eval vm_compute in "!protected.keys.contains(key)"%string.
Definition path_requirement_name req := match req with
  | HasNominations => "!named.is_empty()"%string
  | HasConfiguredPacks => "self.named_packs.is_some()"%string
  end.
Redirect "named-raw-needs-path" Eval vm_compute in
  (String.concat " && " (map path_requirement_name path_requirements)).

Print Assumptions named_omission_requires_membership_and_custody.
Print Assumptions replaced_path_blocks_named_omission.
Print Assumptions no_pack_does_not_require_a_path.
Print Assumptions named_filter_exact.

(* The complete planner marks the plan that can consume named ancestry.
   The separately verified file fallback cannot consume it. Neither an
   empty named batch nor a file-only fallback requires pack payload reads. *)
Definition named_raw_needs_ranges (named_batch nominated : bool) := named_batch && nominated.
Definition named_raw_ranges_admit named_batch nominated all_ranges_ok :=
  negb (named_raw_needs_ranges named_batch nominated) || all_ranges_ok.

Theorem named_omission_requires_all_pack_ranges ranges_ok :
  named_raw_ranges_admit true true ranges_ok = true -> ranges_ok = true.
Proof. exact (fun H => H). Qed.

Theorem no_named_omission_reads_no_pack_ranges named_batch :
  named_raw_needs_ranges named_batch false = false.
Proof. destruct named_batch; reflexivity. Qed.

Theorem file_only_fallback_reads_no_pack_ranges nominated :
  named_raw_needs_ranges false nominated = false.
Proof. reflexivity. Qed.

Redirect "named-raw-needs-ranges" Eval vm_compute in "named_batch && !named.is_empty()"%string.
Print Assumptions named_omission_requires_all_pack_ranges.
Print Assumptions no_named_omission_reads_no_pack_ranges.
Print Assumptions file_only_fallback_reads_no_pack_ranges.

(* An open, verified inode is reusable only for the same key. Custody and
   fs-verity of that descriptor are I/O premises; every range is still
   checked against its own digest. *)
Definition pack_reopen (open : option nat) key :=
  match open with None => true | Some previous => negb (Nat.eqb previous key) end.

Theorem pack_reuse_only_same_key open key :
  pack_reopen open key = false -> open = Some key.
Proof.
  destruct open as [previous|]; cbn; try discriminate.
  now rewrite Bool.negb_false_iff, Nat.eqb_eq; intros ->.
Qed.

Theorem pack_same_key_stays_open key : pack_reopen (Some key) key = false.
Proof. cbn. now rewrite Nat.eqb_refl. Qed.

Redirect "named-pack-reopen" Eval vm_compute in
  "file.as_ref().is_none_or(|(open, _)| *open != key)"%string.
Print Assumptions pack_reuse_only_same_key.
Print Assumptions pack_same_key_stays_open.

(* An fd held from successful readback prevents inode-number reuse. Match
   both fields on a fresh no-follow open beneath the verified directory. *)
Definition pack_same_inode (held_dev held_ino named_dev named_ino : nat) :=
  Nat.eqb held_dev named_dev && Nat.eqb held_ino named_ino.

Theorem pack_publish_requires_exact_inode held_dev held_ino named_dev named_ino :
  pack_same_inode held_dev held_ino named_dev named_ino = true ->
  held_dev = named_dev /\ held_ino = named_ino.
Proof. unfold pack_same_inode. now rewrite Bool.andb_true_iff, !Nat.eqb_eq. Qed.

Redirect "named-pack-same-inode" Eval vm_compute in
  "held.dev() == named.dev() && held.ino() == named.ino()"%string.
Print Assumptions pack_publish_requires_exact_inode.

(* The selected hard-link name and the preparation name are separate directory
   entries. Once the selected entry names the prepared inode, rebinding or
   removing the preparation entry cannot change that selected binding. *)
Definition pack_selected_binding (selected prepared : nat) := Nat.eqb selected prepared.
Definition change_preparation_name (selected _replacement : nat) := selected.

Theorem selected_binding_ignores_preparation_name selected prepared replacement :
  pack_selected_binding selected prepared = true ->
  change_preparation_name selected replacement = prepared.
Proof. unfold pack_selected_binding, change_preparation_name. now rewrite Nat.eqb_eq. Qed.

Print Assumptions selected_binding_ignores_preparation_name.

(* An admission probe has no authority. A successful result permits the
   owner to attempt publication; refusal cannot call the publisher. *)
Definition pack_directory_admission (probe_ok : bool) := probe_ok.

Theorem pack_directory_admission_requires_probe probe_ok :
  pack_directory_admission probe_ok = true -> probe_ok = true.
Proof. exact (fun h => h). Qed.

Redirect "named-pack-admission" Eval vm_compute in "probe?"%string.
Print Assumptions pack_directory_admission_requires_probe.

(* The raw append plan decides funding. Its admission must precede any
   attempt to allocate or link a pack. Once custody is secured, a later raw
   failure may leave a pack; it is not the preflight refusal case. These are
   call-order events, not a model of Linux allocation or sector durability. *)
Inductive pack_move_event :=
  | PackPlanFunded (key : nat)
  | PackCustodyAttempted (key : nat)
  | PackCustodyConfirmed (key : nat)
  | PackRootSelected (key : nat).

Definition pack_move_effects (key : nat) (funded : bool)
    (custody : option nat) (selected : bool) : list pack_move_event :=
  if funded then
    [PackPlanFunded key; PackCustodyAttempted key] ++
    match custody with
    | Some bound => if Nat.eqb key bound then
        PackCustodyConfirmed bound :: if selected then [PackRootSelected key] else []
      else []
    | None => []
    end
  else [].

Theorem pack_funding_refusal_never_attempts_custody key custody selected :
  pack_move_effects key false custody selected = [].
Proof. reflexivity. Qed.

Theorem pack_selection_follows_funding_and_exact_custody key funded custody selected :
  In (PackRootSelected key) (pack_move_effects key funded custody selected) ->
  funded = true /\ custody = Some key /\ selected = true /\
  pack_move_effects key funded custody selected =
    [PackPlanFunded key; PackCustodyAttempted key;
     PackCustodyConfirmed key; PackRootSelected key].
Proof.
  destruct funded, custody as [bound|], selected; cbn; try contradiction;
    try (intros [H | [H | []]]; discriminate).
  all: destruct (key =? bound) eqn:E; cbn;
    try (intros [H | [H | []]]; discriminate).
  all: apply Nat.eqb_eq in E; subst bound; intros H.
  - repeat split.
  - destruct H as [H | [H | [H | []]]]; discriminate.
Qed.

Print Assumptions pack_funding_refusal_never_attempts_custody.
Print Assumptions pack_selection_follows_funding_and_exact_custody.

(* For a fresh unnamed inode, a directory link is attempted only after
   verity, file sync and exact readback. The model assumes Linux preserves
   an open unnamed inode and linkat binds the held description. It does
   not grant deletion authority over preexisting staging files. *)
Definition fresh_pack_link_allowed sealed synced verified :=
  sealed && synced && verified.

Theorem no_fresh_name_after_failed_seal synced verified :
  fresh_pack_link_allowed false synced verified = false.
Proof. reflexivity. Qed.

Theorem fresh_pack_link_has_complete_inode sealed synced verified :
  fresh_pack_link_allowed sealed synced verified = true ->
  sealed = true /\ synced = true /\ verified = true.
Proof. unfold fresh_pack_link_allowed; rewrite !andb_true_iff; tauto. Qed.

Redirect "named-pack-link-order" Eval vm_compute in
  "enable(&file)|file.sync_all()|file.read_exact_at(&mut check, 0).map_err(err)?;|fs::linkat(CWD, proc_fd, &self.dir|self.dir.sync_all()"%string.
Print Assumptions no_fresh_name_after_failed_seal.
Print Assumptions fresh_pack_link_has_complete_inode.

(* The local pack CLI is registered only on Linux with block-volume.
   Registration lets the CLI reach the existing local guard. Routing still
   requires a reachable owner; it cannot switch to an offline volume. *)
Definition pack_cli_reaches_owner linux block_volume local_guard unique_owner :=
  linux && block_volume && local_guard && unique_owner.

Theorem enabled_local_pack_cli_reaches_the_owner :
  pack_cli_reaches_owner true true true true = true.
Proof. reflexivity. Qed.

Theorem pack_cli_requires_local_guard_and_unique_owner linux block_volume local_guard owner :
  pack_cli_reaches_owner linux block_volume local_guard owner = true ->
  linux = true /\ block_volume = true /\ local_guard = true /\ owner = true.
Proof. destruct linux, block_volume, local_guard, owner; cbn; intuition discriminate. Qed.

(* Registering a local CLI command does not create a remote route. *)
Definition pack_cli_reaches_owner_remotely (_signed : bool) := false.

Theorem signed_remote_request_cannot_enter_pack_cli :
  pack_cli_reaches_owner_remotely true = false.
Proof. reflexivity. Qed.

Print Assumptions signed_remote_request_cannot_enter_pack_cli.
Print Assumptions enabled_local_pack_cli_reaches_the_owner.
Print Assumptions pack_cli_requires_local_guard_and_unique_owner.

(* The attachment instance is an opaque name of this running backend.
   Status only observes. Mutation admission does not authorize publication;
   the owner must still check the dataset identity, funding and custody. *)
Definition pack_instance_allows (status : bool) (current : nat) (request : option nat) :=
  status || match request with Some instance => Nat.eqb instance current | None => false end.

Theorem pack_mutation_requires_this_instance current request :
  pack_instance_allows false current request = true -> request = Some current.
Proof.
  destruct request as [instance|]; cbn; try discriminate.
  intros E. apply Nat.eqb_eq in E. now subst instance.
Qed.

Theorem pack_status_allows_observation_without_instance current :
  pack_instance_allows true current None = true.
Proof. reflexivity. Qed.

Redirect "named-pack-instance" Eval vm_compute in
  "matches!(action, NamedPackAction::Status) || instance == Some(self.instance())"%string.
Print Assumptions pack_mutation_requires_this_instance.
Print Assumptions pack_status_allows_observation_without_instance.

(* On the settled raw singleton the fresh selector/receipt check must
   exclude any cold root other than the exact graph being scanned. A
   different root or a live reference permits no namespace mutation. *)
Definition pack_retirement_allowed (selected scanned : nat) (reachable : bool) :=
  Nat.eqb selected scanned && negb reachable.

Theorem pack_retirement_requires_exact_unreachable_graph selected scanned reachable :
  pack_retirement_allowed selected scanned reachable = true ->
  selected = scanned /\ reachable = false.
Proof.
  unfold pack_retirement_allowed. rewrite andb_true_iff, Nat.eqb_eq, negb_true_iff.
  exact (fun h => h).
Qed.

(* Stable observations at the directory barriers, not a model of ext4
   bookkeeping. An interrupted or unacknowledged removal may replay its
   last unlink. Once custody is absent, a staging alias cannot reappear. *)
Inductive pack_name_cut := BeforeAliasSync | AfterAliasSync | AfterCustodySync.

Definition recover_pack_names (cut : pack_name_cut) (last_unlink_persisted : bool) :=
  match cut with
  | BeforeAliasSync => (negb last_unlink_persisted, true)
  | AfterAliasSync => (false, negb last_unlink_persisted)
  | AfterCustodySync => (false, false)
  end.

Theorem no_staging_alias_without_custody cut persisted :
  snd (recover_pack_names cut persisted) = false ->
  fst (recover_pack_names cut persisted) = false.
Proof. destruct cut; cbn; congruence. Qed.

Theorem durable_pack_retirement_releases_both_names persisted :
  recover_pack_names AfterCustodySync persisted = (false, false).
Proof. reflexivity. Qed.

Redirect "named-pack-retire-root" Eval vm_compute in
  "receipt.payload_digest == current_digest"%string.
Print Assumptions pack_retirement_requires_exact_unreachable_graph.
Print Assumptions no_staging_alias_without_custody.
Print Assumptions durable_pack_retirement_releases_both_names.

(* Retirement pays for a fresh selector and its receipt, root and generation
   frames before I/O. Bound the total framed quote, not the root length used
   to admit the separate fast replacement operation. A fitting quote does
   not authenticate anything by itself. *)
Definition pack_retirement_read_fits reads framed_bytes :=
  (reads <=? 8) && (framed_bytes <=? 128 * 1024).

Theorem pack_retirement_read_fits_exact reads framed_bytes :
  pack_retirement_read_fits reads framed_bytes = true <->
  reads <= 8 /\ framed_bytes <= 128 * 1024.
Proof. unfold pack_retirement_read_fits. now rewrite andb_true_iff, !Nat.leb_le. Qed.

Redirect "named-pack-retire-credit" Eval vm_compute in
  "super::ReplacementReadCredit { reads: 8, bytes: 128 * 1024 }"%string.
Print Assumptions pack_retirement_read_fits_exact.

(* A staging-only file never supplied selected custody. The caller has
   checked the exact retained graph under the locked owner. A successful
   unlink must also have one authenticated, sealed local name. This models
   directory observations, not concurrent updates by external writers. *)
Definition unbound_pack_retirement_allowed selected scanned reachable
    (custody sealed exact : bool) (links : nat) :=
  pack_retirement_allowed selected scanned reachable && negb custody &&
  sealed && exact && Nat.eqb links 1.

Theorem unbound_pack_retirement_requires_only_owned_staging
    selected scanned reachable custody sealed exact links :
  unbound_pack_retirement_allowed selected scanned reachable custody sealed exact links = true ->
  selected = scanned /\ reachable = false /\ custody = false /\
  sealed = true /\ exact = true /\ links = 1.
Proof.
  unfold unbound_pack_retirement_allowed.
  rewrite !andb_true_iff, Nat.eqb_eq, negb_true_iff.
  intros [[[[Hgraph Hcustody] Hsealed] Hexact] Hlinks].
  apply pack_retirement_requires_exact_unreachable_graph in Hgraph.
  tauto.
Qed.

(* Before the staging directory sync, the unlink can be replayed. A
   staging-only removal never writes or creates a custody name. *)
Definition recover_unbound_pack_names staging_synced unlink_persisted :=
  (negb (staging_synced || unlink_persisted), false).

Theorem confirmed_unbound_pack_retirement_leaves_no_name persisted :
  recover_unbound_pack_names true persisted = (false, false).
Proof. reflexivity. Qed.

Redirect "named-pack-unbound-link" Eval vm_compute in
  "if held.nlink() != 1 {"%string.
Print Assumptions unbound_pack_retirement_requires_only_owned_staging.
Print Assumptions confirmed_unbound_pack_retirement_leaves_no_name.

From Stdlib Require Import micromega.Lia.

Section PackedSpan.
Context {Byte : Type}.

Definition retained_allocation (allocation : list Byte) (offset count : nat) :=
  firstn count (skipn offset allocation).

Theorem coalesced_span_read_exact (allocation prefix suffix : list Byte) offset count :
  offset + count <= List.length allocation ->
  let retained := retained_allocation allocation offset count in
  firstn count (skipn (List.length prefix) (prefix ++ retained ++ suffix)) = retained.
Proof.
  intro fit. cbn. unfold retained_allocation.
  assert (length_exact : List.length (firstn count (skipn offset allocation)) = count).
  { rewrite length_firstn, length_skipn, Nat.min_l; lia. }
  rewrite skipn_app, skipn_all, Nat.sub_diag. cbn.
  rewrite firstn_app, <- length_exact at 1.
  rewrite firstn_all, length_exact, Nat.sub_diag. now rewrite app_nil_r.
Qed.
(* The key identifies a single immutable backing inode in this turn.
   Compare the absolute byte start and the retained byte count, not the
   address of a logical span or its offset relative to its allocation. *)
Definition pack_slice_identity {Key : Type} (key : Key) (first begin count : nat) :=
  (key, first + begin, count).

Theorem same_pack_slice_can_reuse_one_copy {Key : Type} (contents : Key -> list Byte)
    key first begin count other_key other_first other_begin other_count prefix suffix :
  pack_slice_identity key first begin count =
    pack_slice_identity other_key other_first other_begin other_count ->
  first + begin + count <= List.length (contents key) ->
  let retained := retained_allocation (contents key) (first + begin) count in
  firstn other_count (skipn (List.length prefix) (prefix ++ retained ++ suffix)) =
    retained_allocation (contents other_key) (other_first + other_begin) other_count.
Proof.
  unfold pack_slice_identity. intros identical fit.
  injection identical as -> start ->. rewrite <- start.
  apply coalesced_span_read_exact, fit.
Qed.
End PackedSpan.

(* The adapter converts validated page coordinates to byte offsets; the
   unchanged Rust slice operation refuses if those offsets are out of range.
   The theorem assumes the input allocation was authenticated and the new
   slice is placed at the chosen prefix. It does not prove hashing or I/O. *)
Redirect "named-pack-retained-slice" Eval vm_compute in
  "allocation.get(begin..end)"%string.
Print Assumptions coalesced_span_read_exact.

Redirect "named-pack-slice-identity" Eval vm_compute in
  "(span.reference.object_key, begin, retained.len())"%string.
Print Assumptions same_pack_slice_can_reuse_one_copy.

(* Moving a whole authenticated source range supplies the bytes for every
   new page. This models coordinates, not BLAKE3 or kernel verity. *)
Definition placed_page (first delta : nat) := first + delta.

Theorem placed_page_fits first count delta capacity :
  delta < count -> first + count <= capacity -> S (placed_page first delta) <= capacity.
Proof. unfold placed_page. intros H Fit. apply Nat.le_trans with (first + count); auto.
  rewrite <- Nat.add_succ_r. now apply Nat.add_le_mono_l.
Qed.

Theorem placed_pages_keep_order first left right :
  left < right -> placed_page first left < placed_page first right.
Proof. unfold placed_page. now apply Nat.add_lt_mono_l. Qed.

Redirect "named-pack-page-index" Eval vm_compute in
  "u32::from(first) + u32::from(delta)"%string.
Print Assumptions placed_page_fits.
Print Assumptions placed_pages_keep_order.

(* Only an absent identity adds bytes. Assume the output is initially empty
   and its prior length is bounded; this proves the invariant for one turn. *)
Definition pack_output_charge present used retained capacity :=
  if present : bool then Some used
  else if retained <=? capacity - used then Some (used + retained) else None.

Theorem pack_output_charge_respects_capacity present used retained capacity next :
  used <= capacity ->
  pack_output_charge present used retained capacity = Some next ->
  next <= capacity.
Proof.
  unfold pack_output_charge. intros bound charged.
  destruct present.
  - now injection charged as <-.
  - destruct (retained <=? capacity - used) eqn:fit; [| discriminate].
    injection charged as <-. apply Nat.leb_le in fit. lia.
Qed.

Redirect "named-pack-slice-fits" Eval vm_compute in
  "retained.len() <= capacity - bytes.len()"%string.
Print Assumptions pack_output_charge_respects_capacity.

(* Per pack key, select the union of retained pages and emit it in source
   order. Every retained interval stays contiguous, even if several logical
   spans overlap or if discarded pages separate intervals. The adapter uses
   one low bit per validated page and popcounts only bits below the interval
   start; each bit is set by at least one retained interval for that key. *)
Fixpoint compact_pack_pages {Page : Type} (selected : nat -> bool) start
    (pages : list Page) : list Page :=
  match pages with
  | [] => []
  | page :: rest =>
      let tail := compact_pack_pages selected (S start) rest in
      if selected start then page :: tail else tail
  end.

Lemma compact_pack_pages_app {Page : Type} selected start (left right : list Page) :
  compact_pack_pages selected start (left ++ right) =
  compact_pack_pages selected start left ++
    compact_pack_pages selected (start + List.length left) right.
Proof.
  revert start. induction left as [|page left IH]; intros start; cbn.
  - now rewrite Nat.add_0_r.
  - rewrite IH, Nat.add_succ_r. now destruct (selected start).
Qed.

Lemma compact_pack_pages_ranks {Page : Type} selected start (pages : list Page) :
  List.length (compact_pack_pages selected start pages) =
    List.length (filter selected (seq start (List.length pages))).
Proof.
  revert start. induction pages as [|page pages IH]; intros start; cbn; [reflexivity|].
  now destruct (selected start); cbn; rewrite IH.
Qed.

Lemma compact_pack_pages_keeps_interval {Page : Type} selected start (pages : list Page) :
  (forall index, index < List.length pages -> selected (start + index) = true) ->
  compact_pack_pages selected start pages = pages.
Proof.
  revert start. induction pages as [|page pages IH]; intros start kept; cbn; [reflexivity|].
  assert (head : selected start = true).
  { replace start with (start + 0) by lia. apply kept. cbn. lia. }
  rewrite head, IH; [reflexivity|].
  intros index inside. replace (S start + index) with (start + S index) by lia.
  apply kept. cbn. lia.
Qed.

Theorem overlapping_pack_slice_reads_exact {Page : Type} selected
    (destination source_prefix retained source_suffix : list Page) :
  (forall index, index < List.length retained ->
    selected (List.length source_prefix + index) = true) ->
  let first := List.length source_prefix in
  let rank := List.length (filter selected (seq 0 first)) in
  let output := destination ++
    compact_pack_pages selected 0 (source_prefix ++ retained ++ source_suffix) in
  firstn (List.length retained) (skipn (List.length destination + rank) output) = retained.
Proof.
  intros kept. cbn zeta. rewrite !compact_pack_pages_app. cbn.
  rewrite (compact_pack_pages_keeps_interval _ _ retained kept).
  rewrite <- (compact_pack_pages_ranks selected 0 source_prefix), <- length_app.
  rewrite app_assoc.
  set (prefix := destination ++ compact_pack_pages selected 0 source_prefix).
  set (tail := compact_pack_pages selected (List.length source_prefix + List.length retained) source_suffix).
  rewrite skipn_app, skipn_all, Nat.sub_diag. cbn.
  rewrite firstn_app, firstn_all, Nat.sub_diag. now rewrite app_nil_r.
Qed.

Redirect "named-pack-page-selected" Eval vm_compute in
  "mask & (1u64 << page) != 0"%string.
Redirect "named-pack-page-rank" Eval vm_compute in
  "((mask & ((1u64 << first) - 1)).count_ones() as u16)"%string.
Print Assumptions overlapping_pack_slice_reads_exact.
Print Assumptions compact_pack_pages_ranks.

(* The coalescer takes at most four rows before charging the output.
   Admission may stop earlier. The backend still authenticates all chosen
   source bindings and checks the actual output charge separately. *)
Fixpoint pack_source_prefix (capacity : nat) (rows : list nat) :=
  match rows with
  | nil => nil
  | cost :: rest =>
      if cost <=? capacity then cost :: pack_source_prefix (capacity - cost) rest else nil
  end.

Lemma charged_pack_prefix_bound rows capacity :
  List.length (pack_source_prefix capacity rows) <= List.length rows /\
  fold_right Nat.add 0 (pack_source_prefix capacity rows) <= capacity.
Proof.
  revert capacity. induction rows as [|cost rest IH]; intro capacity; cbn; [lia|].
  destruct (cost <=? capacity) eqn:fit; cbn; [|lia].
  apply Nat.leb_le in fit. specialize (IH (capacity - cost)). lia.
Qed.

Theorem coalescing_source_turn_bounded rows capacity :
  let chosen := pack_source_prefix capacity (firstn 4 rows) in
  List.length chosen <= 4 /\ fold_right Nat.add 0 chosen <= capacity.
Proof.
  cbn zeta. pose proof (charged_pack_prefix_bound (firstn 4 rows) capacity).
  rewrite length_firstn in H. pose proof (Nat.le_min_l 4 (List.length rows)). lia.
Qed.

Lemma fitting_pack_prefix_keeps_all rows capacity :
  fold_right Nat.add 0 rows <= capacity ->
  pack_source_prefix capacity rows = rows.
Proof.
  revert capacity. induction rows as [|cost rest IH]; intros capacity fits; cbn in *; [reflexivity|].
  destruct (cost <=? capacity) eqn:fit.
  - rewrite IH; [reflexivity|lia].
  - apply Nat.leb_gt in fit. lia.
Qed.

Theorem coalescing_keeps_all_fitting_sources rows capacity :
  List.length rows <= 4 -> fold_right Nat.add 0 rows <= capacity ->
  pack_source_prefix capacity (firstn 4 rows) = rows.
Proof.
  intros count fits. rewrite firstn_all2 by exact count.
  now apply fitting_pack_prefix_keeps_all.
Qed.

Print Assumptions coalescing_keeps_all_fitting_sources.

(* The kernel supplies a stable graph during admission. Edges are the
   observed slave links, partition parents and block-addressable loop
   backing devices. An incomplete walk cannot allow. *)
Definition pack_graph_limit := 64.
Definition charge_pack_edge remaining :=
  match remaining with 0 => None | S rest => Some rest end.

Fixpoint charge_pack_edges remaining edges :=
  match edges with
  | 0 => Some remaining
  | S rest =>
      match charge_pack_edge remaining with
      | None => None
      | Some credit => charge_pack_edges credit rest
      end
  end.

Theorem complete_pack_edge_walk_is_bounded remaining edges left :
  charge_pack_edges remaining edges = Some left -> edges + left = remaining.
Proof.
  revert remaining; induction edges; intros [|remaining] hit; simpl in hit;
    try discriminate; try (inversion hit; reflexivity).
  apply IHedges in hit. lia.
Qed.

Section PackGraph.
Variable Key : Type.
Variable serving : Key -> Prop.
Variable dependencies : Key -> list Key.
Inductive reaches_serving : Key -> Prop :=
| reaches_here : forall key, serving key -> reaches_serving key
| reaches_via : forall key child, In child (dependencies key) ->
    reaches_serving child -> reaches_serving key.

Theorem completed_pack_walk_excludes_dependency (visited : Key -> Prop) start :
  visited start ->
  (forall key child, visited key -> In child (dependencies key) -> visited child) ->
  (forall key, visited key -> ~ serving key) -> ~ reaches_serving start.
Proof.
  intros root closed absent reached. induction reached as [key hit|key child edge _ IH].
  - exact (absent key root hit).
  - apply IH. exact (closed key child root edge).
Qed.
Theorem admitted_pack_walk_excludes_dependency (observed : Key -> Prop) start :
  observed start ->
  (forall key child, observed key -> In child (dependencies key) -> observed child) ->
  (forall key, serving key -> ~ observed key) -> ~ reaches_serving start.
Proof.
  intros root closed absent.
  apply (completed_pack_walk_excludes_dependency observed start root closed).
  intros key member target. exact (absent key target member).
Qed.
Theorem admitted_pack_roster_excludes_dependency
    (observed : Key -> Prop) (roots : list Key) :
  (forall key, In key roots -> observed key) ->
  (forall key child, observed key -> In child (dependencies key) -> observed child) ->
  (forall key, serving key -> ~ observed key) ->
  forall start, In start roots -> ~ reaches_serving start.
Proof.
  intros seeded closed absent start member.
  apply (admitted_pack_walk_excludes_dependency observed start);
    [exact (seeded start member) | exact closed | exact absent].
Qed.
End PackGraph.

Theorem charged_roster_and_walk_is_bounded budget roots edges left :
  (exists remaining, charge_pack_edges budget roots = Some remaining /\
    charge_pack_edges remaining edges = Some left) -> roots + edges + left = budget.
Proof.
  intros [remaining [roster walk]].
  apply complete_pack_edge_walk_is_bounded in roster, walk. lia.
Qed.

Redirect "named-pack-graph-charge-roots" Eval vm_compute in "GRAPH_EDGES.checked_sub(nodes.len())"%string.
Print Assumptions admitted_pack_roster_excludes_dependency.
Print Assumptions charged_roster_and_walk_is_bounded.

(* A loop source must be observed before the walk charges its data edge
   and its optional journal edge. An unknown source never yields a list. *)
Definition pack_loop_edges {Key : Type} (source journal : option Key)
    : option (Key * option Key) :=
  match source with Some key => Some (key, journal) | None => None end.

Theorem completed_loop_edges_charge_observed_source {Key : Type}
    (source journal : option Key) data extra :
  pack_loop_edges source journal = Some (data, extra) ->
  source = Some data /\ journal = extra.
Proof.
  destruct source; simpl; intros done; inversion done. auto.
Qed.

Redirect "named-pack-loop-source" Eval vm_compute in "block_path(source).map(|data| (data, journal))"%string.
Print Assumptions completed_loop_edges_charge_observed_source.

(* The fallback roster starts only on a filesystem whose extra block
   devices the held-descriptor probe knows how to check. *)
Definition pack_known_filesystem kind :=
  N.eqb kind 0xef53%N || N.eqb kind 0x58465342%N.

Theorem completed_fallback_filesystem_is_known kind :
  pack_known_filesystem kind = true -> kind = 0xef53%N \/ kind = 0x58465342%N.
Proof. unfold pack_known_filesystem; rewrite Bool.orb_true_iff, !N.eqb_eq; auto. Qed.

Redirect "named-pack-known-filesystem" Eval vm_compute in "matches!(kind, EXT4_SUPER_MAGIC | XFS_SUPER_MAGIC)"%string.
Print Assumptions completed_fallback_filesystem_is_known.

(* Geometry that reports an external log cannot supply a complete
   dependency roster until the mounted log has been observed. *)
Definition pack_external_log_missing {Key : Type}
    (require_log : bool) (observed : option Key) : bool :=
  require_log && match observed with Some _ => false | None => true end.

Theorem completed_required_pack_log_is_observed {Key : Type}
    (observed : option Key) :
  pack_external_log_missing true observed = false ->
  exists log, observed = Some log.
Proof. destruct observed; simpl; intros done; [eauto | discriminate]. Qed.

Redirect "named-pack-external-log-required" Eval vm_compute in "require_log && observed.is_none()"%string.
Print Assumptions completed_required_pack_log_is_observed.

(* Opaque frontends include ublk, NBD and SCSI disks below a Linux
   iSCSI session. Their server storage is not in the kernel block graph.
   The iSCSI transport names its session device session%u and scans SCSI
   targets below it. The refinement requires stable canonical sysfs paths;
   a decimal session component is conservatively opaque even without opening
   a device or enumerating the host's session list. RAM (brd and zram)
   is also disallowed: it is locally visible but sync cannot make its
   block contents survive a reboot. A zram writeback edge does not make
   the device itself persistent. The same reachability proof applies to
   each excluded class, including leaves below stacked devices. *)
Theorem admitted_pack_roster_excludes_disallowed_nodes {Key : Type}
    (disallowed : Key -> bool) edges observed roots :
  (forall key, In key roots -> In key observed) ->
  (forall key child, In key observed -> In child (edges key) -> In child observed) ->
  existsb disallowed observed = false ->
  forall root, In root roots ->
    ~ reaches_serving Key (fun key => disallowed key = true) edges root.
Proof.
  intros seeded closed clear.
  apply (admitted_pack_roster_excludes_dependency Key
    (fun key => disallowed key = true) edges (fun key => In key observed) roots seeded closed).
  intros key blocked hit. assert (existsb disallowed observed = true) as conflict.
  { apply existsb_exists. exists key; auto. }
  congruence.
Qed.

Redirect "named-pack-ublk-dependency" Eval vm_compute in
  "dependencies.iter().any(|node| node.file_name().is_some_and(|name| name.as_encoded_bytes().starts_with(b""ublkb"")))"%string.
Redirect "named-pack-nbd-dependency" Eval vm_compute in
  "dependencies.iter().any(|node| node.file_name().is_some_and(|name| name.as_encoded_bytes().starts_with(b""nbd"")))"%string.
Redirect "named-pack-iscsi-dependency" Eval vm_compute in
  "dependencies.iter().any(|node| node.components().any(|part| {
    part.as_os_str().as_encoded_bytes().strip_prefix(b""session"")
        .is_some_and(|id| !id.is_empty() && id.iter().all(u8::is_ascii_digit))
}))"%string.
Redirect "named-pack-ram-dependency" Eval vm_compute in
  "dependencies.iter().any(|node| {
    node.parent() == Some(Path::new(""/sys/devices/virtual/block""))
        && node.file_name().is_some_and(|name| {
            let name = name.as_encoded_bytes();
            name.strip_prefix(b""ram"").or_else(|| name.strip_prefix(b""zram""))
                .is_some_and(|id| !id.is_empty() && id.iter().all(u8::is_ascii_digit))
        })
})"%string.
Print Assumptions admitted_pack_roster_excludes_disallowed_nodes.

(* Kernel observations contain the effective option, not just differences
   from filesystem defaults. Each held ext4 filesystem in the backing walk
   supplies one observation; a failed read cannot produce one. The operator
   keeps the observed mount policy stable during each custody operation. *)
Definition pack_ext4_barriers_on (options : list string) : bool :=
  existsb (String.eqb "barrier") options.

Theorem admitted_pack_ext4_mount_reports_barrier {Mount : Type}
    (options : Mount -> list string) (mounts : list Mount) :
  forallb (fun mount => pack_ext4_barriers_on (options mount)) mounts = true ->
  forall mount, In mount mounts -> In "barrier"%string (options mount).
Proof.
  intros accepted mount member.
  apply forallb_forall with (x := mount) in accepted; [|exact member].
  apply existsb_exists in accepted as [option [present equal]].
  apply String.eqb_eq in equal. now subst option.
Qed.

Redirect "named-pack-ext4-barriers-on" Eval vm_compute in
  "options.split(|&byte| byte == b'\n').any(|line| line == b""barrier"")"%string.
Print Assumptions admitted_pack_ext4_mount_reports_barrier.

(* The row is complete and belongs to the held mount ID. Linux reports
   effective Btrfs NOBARRIER as a superblock option on that row. *)
Definition pack_btrfs_barriers_on (options : list string) : bool :=
  negb (existsb (String.eqb "nobarrier") options).

Theorem admitted_pack_btrfs_mount_has_no_nobarrier (observed : option (list string)) :
  (match observed with
   | Some options => pack_btrfs_barriers_on options
   | None => false
   end) = true ->
  exists options, observed = Some options /\ ~ In "nobarrier"%string options.
Proof.
  destruct observed as [options|]; simpl; [|discriminate].
  unfold pack_btrfs_barriers_on. rewrite Bool.negb_true_iff.
  intros absent. exists options. split; [reflexivity|].
  intro present. assert (existsb (String.eqb "nobarrier") options = true) as yes.
  { apply existsb_exists. exists "nobarrier"%string. split; [exact present|apply String.eqb_refl]. }
  congruence.
Qed.

Redirect "named-pack-btrfs-barriers-on" Eval vm_compute in
  "!options.split(|&byte| byte == b',').any(|option| option == b""nobarrier"")"%string.
Print Assumptions admitted_pack_btrfs_mount_has_no_nobarrier.

(* Linux reports zero metadata sectors for a transient snapshot. A valid
   persistent snapshot reports its header and exception metadata sectors.
   Assume a complete status response for the active device and no reload
   during custody; generic DM status is not a full hardware certificate. *)
Definition pack_snapshot_metadata_present (metadata : option nat) : bool :=
  match metadata with Some n => 0 <? n | None => false end.

Theorem admitted_dm_snapshot_reports_persistent_metadata metadata :
  pack_snapshot_metadata_present metadata = true ->
  exists n, metadata = Some n /\ 0 < n.
Proof.
  destruct metadata as [n|]; simpl; [|discriminate].
  intros positive. exists n. split; [reflexivity|now apply Nat.ltb_lt].
Qed.

Redirect "named-pack-dm-snapshot" Eval vm_compute in
  "metadata_sectors.is_some_and(|sectors| sectors > 0)"%string.
Print Assumptions admitted_dm_snapshot_reports_persistent_metadata.

Redirect "named-pack-block-dependency" Eval vm_compute in "dependencies.contains(serving)"%string.
Print Assumptions admitted_pack_walk_excludes_dependency.

Redirect "named-pack-graph-limit" Eval vm_compute in "64"%string.
Redirect "named-pack-graph-charge" Eval vm_compute in "remaining.checked_sub(1)"%string.
Print Assumptions complete_pack_edge_walk_is_bounded.
Print Assumptions completed_pack_walk_excludes_dependency.

(* A singleton continuation only inspects the part of the same four-row
   window that was not read by the initial prefix, stopping at an oversized
   row. Multi-source attempts have no continuation. *)
Definition pack_singletons capacity {Key : Type} :=
  fix fitting (rows : list (nat * Key)) :=
    match rows with
    | nil => nil
    | (count, key) :: rest =>
        if count <=? capacity then key :: fitting rest else nil
    end.

Lemma pack_singletons_fit_and_count {Key : Type} (rows : list (nat * Key)) capacity :
  List.length (pack_singletons capacity rows) <= List.length rows.
Proof.
  induction rows as [|[count key] rest IH]; simpl; [lia|].
  destruct (count <=? capacity); simpl; lia.
Qed.

Theorem coalescing_reads_at_most_four_with_singletons {Key : Type}
    (rows : list (nat * Key)) first capacity :
  first <= List.length (firstn 4 rows) ->
  first + (if first =? 1 then
    List.length (pack_singletons capacity (skipn first (firstn 4 rows))) else 0) <= 4.
Proof.
  intro fit. pose proof (length_firstn 4 rows) as total.
  pose proof (Nat.le_min_l 4 (List.length rows)).
  destruct (first =? 1); [|lia].
  pose proof (pack_singletons_fit_and_count (skipn first (firstn 4 rows)) capacity) as suffix.
  rewrite length_skipn in suffix. lia.
Qed.

Redirect "named-pack-singleton-fits" Eval vm_compute in
  "count <= usize::from(volume_map_wire::MAX_PACK_BLOCKS)"%string.
Print Assumptions coalescing_reads_at_most_four_with_singletons.

(* Only space and quota refusals on a fresh still-unnamed inode grant a
   retry. Naming and entering the Pool append are separate boundaries. *)
Inductive pack_prepare_result :=
| PackUnnamedNoSpace | PackUnnamedQuota
| PackNamedOrOtherFailure | PackPublicationUncertain | PackPublished.

Definition may_retry_compacted_pack (sources : nat) (outcome : pack_prepare_result) :=
  (1 <? sources) &&
  match outcome with PackUnnamedNoSpace | PackUnnamedQuota => true | _ => false end.

Theorem smaller_pack_retry_only_before_naming sources outcome :
  may_retry_compacted_pack sources outcome = true <->
  1 < sources /\ (outcome = PackUnnamedNoSpace \/ outcome = PackUnnamedQuota).
Proof.
  unfold may_retry_compacted_pack. rewrite Bool.andb_true_iff, Nat.ltb_lt.
  destruct outcome; cbn; intuition discriminate.
Qed.

Redirect "named-pack-unnamed-capacity" Eval vm_compute in
  "source.raw_os_error() == Some(rustix::io::Errno::NOSPC.raw_os_error()) || source.raw_os_error() == Some(rustix::io::Errno::DQUOT.raw_os_error())"%string.

Theorem smaller_pack_retry_keeps_source_rank base rank :
  base + rank - base = rank.
Proof. lia. Qed.

Redirect "named-pack-retry-unnamed-pressure" Eval vm_compute in
  "candidates.len() > 1 && matches!(&error, PoolRuntimeError::Store(StoreError::UnnamedPackCapacity { .. }))"%string.
Print Assumptions smaller_pack_retry_only_before_naming.
Print Assumptions smaller_pack_retry_keeps_source_rank.

Definition retarget_pack_span {Key : Type} packed chosen (key new_key : Key) :=
  if packed && chosen then new_key else key.

Theorem omitted_pack_span_keeps_key {Key : Type} packed (key new_key : Key) :
  retarget_pack_span packed false key new_key = key.
Proof. now destruct packed. Qed.

Redirect "named-pack-source-limit" Eval vm_compute in
  "4"%string.
Redirect "named-pack-source-charge" Eval vm_compute in
  "remaining.checked_sub(count)"%string.
Redirect "named-pack-retarget-selected" Eval vm_compute in
  "span.pack_page.is_some() && candidates.contains_key(&span.reference.object_key)"%string.
Print Assumptions coalescing_source_turn_bounded.
Print Assumptions omitted_pack_span_keeps_key.

(* The decoder and graph traversal supply every retained leaf, including
   snapshots and reader pins. Only the tagged pack branch can add a range
   to the separate custody namespace. Raw reclaim still charges all keys. *)
Definition pack_graph_row {Key : Type} (charge_raw : bool) (row : Key * bool)
  : option Key * option Key :=
  let (key, packed) := row in
  if packed then (None, Some key)
  else (if charge_raw then Some key else None, None).

Theorem named_pack_projection_preserves_ranges {Key : Type} (rows : list (Key * bool)) :
  map (fun row => snd (pack_graph_row false row)) rows =
  map (fun row => snd (pack_graph_row true row)) rows.
Proof.
  induction rows as [|[key packed] rest IH]; [reflexivity|].
  cbn. now destruct packed; cbn; rewrite IH.
Qed.

Theorem named_pack_projection_omits_raw_key {Key : Type} (key : Key) :
  pack_graph_row false (key, false) = (None, None) /\
  pack_graph_row true (key, false) = (Some key, None).
Proof. now split. Qed.

(* A raw move independently charges each newly opened full allocation.
   Skipping an oversized source leaves the remaining credit available. The
   input list omits already authenticated entries and gives their full sizes. *)
Fixpoint raw_pack_read_charge (remaining : nat) (sources : list nat) : nat :=
  match sources with
  | nil => 0
  | count :: rest =>
      if count <=? remaining then count + raw_pack_read_charge (remaining - count) rest
      else raw_pack_read_charge remaining rest
  end.

Theorem sparse_raw_move_full_reads_bounded sources remaining :
  raw_pack_read_charge remaining sources <= remaining.
Proof.
  revert remaining. induction sources as [|count rest IH]; intro remaining; cbn; [lia|].
  destruct (count <=? remaining) eqn:fit; [|apply IH].
  apply Nat.leb_le in fit. specialize (IH (remaining - count)). lia.
Qed.

Print Assumptions sparse_raw_move_full_reads_bounded.

(* A single-key retirement needs membership in tagged retained rows,
   not their range inventory. Non-target rows cannot hide a later hit. *)
Definition pack_target_matches target (row : nat * bool) :=
  let (key, packed) := row in packed && (key =? target).

Theorem named_pack_target_membership rows target :
  existsb (pack_target_matches target) rows = true <->
  In (target, true) rows.
Proof.
  rewrite existsb_exists. split.
  - intros [[key packed] [Present Match]].
    simpl in Match. apply andb_true_iff in Match. destruct Match as [-> Same].
    apply Nat.eqb_eq in Same. now subst key.
  - intro Present. exists (target, true). split; [exact Present|].
    simpl. now rewrite Nat.eqb_refl.
Qed.

Print Assumptions named_pack_target_membership.

Redirect "named-pack-charge-raw-payload" Eval vm_compute in
  "self.named_pack_target.is_none()"%string.
Redirect "named-pack-target-matches" Eval vm_compute in
  "span.reference.object_key == target"%string.
Print Assumptions named_pack_projection_preserves_ranges.
Print Assumptions named_pack_projection_omits_raw_key.

(* One informational result lives with the attachment, not the Pool. The
   worker remembers only a successful turn that returned retirement keys.
   Reply delivery cannot change the remembered result or authorize retire. *)
Definition completed_coalescing {Turn Key : Type} (previous : option Turn)
    (result : option (Turn * list Key)) (_reply_delivered : bool) : option Turn :=
  match result with Some (done, _ :: _) => Some done | _ => previous end.

Theorem completed_coalescing_visible_without_reply {Turn Key : Type}
    (previous : option Turn) done (key : Key) rest :
  completed_coalescing previous (Some (done, key :: rest)) false = Some done.
Proof. reflexivity. Qed.

Theorem noop_coalescing_keeps_previous {Turn Key : Type}
    (previous : option Turn) done delivered :
  completed_coalescing previous (Some (done, @nil Key)) delivered = previous.
Proof. reflexivity. Qed.

Theorem failed_coalescing_keeps_previous {Turn Key : Type} (previous : option Turn) delivered :
  @completed_coalescing Turn Key previous None delivered = previous.
Proof. reflexivity. Qed.

Redirect "named-pack-remember-coalescing" Eval vm_compute in
  "!done.candidates.is_empty()"%string.
Redirect "named-pack-coalescing-status" Eval vm_compute in
  "requests.last_coalescing.as_ref()"%string.
Print Assumptions completed_coalescing_visible_without_reply.
Print Assumptions noop_coalescing_keeps_previous.
Print Assumptions failed_coalescing_keeps_previous.

Section ColdNamedPackCustody.
Context {Range : Type}.
Variable pack_page : Range -> option nat.
Variable exact_read : Range -> bool.

(* The Runtime enumerates authenticated selected volume maps (including
   snapshot sources) and holds the resolved directory during the walk.
   A successful load represents a verified allocation, not just a name.
   The model does not establish traversal completeness or disk behavior. *)
Definition cold_pack_step range :=
  match pack_page range with
  | Some _ => exact_read range
  | None => true
  end.

(* In the implementation Pool admission precedes the exact cold read and
   precedes any pending selection or reclamation. Graph completeness and
   stability at admission are still premises, not kernel theorems. *)
Definition cold_pack_open backing_clear live snapshots path_matches :=
  backing_clear && (forallb cold_pack_step (live ++ snapshots) && path_matches).

Theorem unverified_named_pack_backing_refuses_open live snapshots path_matches :
  cold_pack_open false live snapshots path_matches = false.
Proof. reflexivity. Qed.

Theorem opened_named_pack_custody_is_exact backing_clear live snapshots path_matches :
  cold_pack_open backing_clear live snapshots path_matches = true ->
  backing_clear = true /\ path_matches = true /\
  forall range page,
    (In range live \/ In range snapshots) ->
    pack_page range = Some page -> exact_read range = true.
Proof.
  unfold cold_pack_open. rewrite !andb_true_iff, forallb_forall.
  intros [independent [checked bound]]. split; [exact independent|].
  split; [exact bound|].
  intros range page retained packed. apply in_or_app in retained.
  specialize (checked range retained). unfold cold_pack_step in checked.
  now rewrite packed in checked.
Qed.

Theorem missing_snapshot_only_pack_refuses_open live snapshots range page :
  In range snapshots -> pack_page range = Some page -> exact_read range = false ->
  cold_pack_open true live snapshots true = false.
Proof.
  intros retained packed missing. destruct (cold_pack_open true live snapshots true) eqn:opened;
    [|reflexivity].
  apply opened_named_pack_custody_is_exact in opened as [_ [_ checked]].
  specialize (checked range page (or_intror retained) packed). congruence.
Qed.
End ColdNamedPackCustody.

Redirect "named-pack-open-verify-span" Eval vm_compute in "span.pack_page.is_some()"%string.
Print Assumptions unverified_named_pack_backing_refuses_open.
Print Assumptions opened_named_pack_custody_is_exact.
Print Assumptions missing_snapshot_only_pack_refuses_open.

(* One positioned read supplies a sequence of complete allocations. A proved
   split describes byte identity, not integrity of an unverified buffer. *)
Section GatheredNamedPackRead.
Variable check : list nat -> nat -> bool.

Fixpoint gathered_exact (rows : list (list nat * nat)) (observed : list nat) : bool :=
  match rows with
  | [] => Nat.eqb (List.length observed) 0
  | (payload, digest) :: tail =>
      check (firstn (List.length payload) observed) digest &&
      gathered_exact tail (skipn (List.length payload) observed)
  end.

Theorem gathered_exact_is_independent rows :
  gathered_exact rows (List.concat (map fst rows)) =
  forallb (fun '(payload, digest) => check payload digest) rows.
Proof.
  induction rows as [|[payload digest] tail IH]; simpl; [reflexivity|].
  rewrite firstn_app, firstn_all, Nat.sub_diag. simpl. rewrite app_nil_r.
  rewrite skipn_app, skipn_all, Nat.sub_diag. simpl. now rewrite IH.
Qed.

Theorem a_failed_row_refuses_gather rows payload digest :
  In (payload, digest) rows -> check payload digest = false ->
  gathered_exact rows (List.concat (map fst rows)) = false.
Proof.
  intros member refused. rewrite gathered_exact_is_independent.
  destruct (forallb _ rows) eqn:ok; [|reflexivity].
  apply forallb_forall with (x := (payload, digest)) in ok; [congruence|exact member].
Qed.
End GatheredNamedPackRead.

Print Assumptions gathered_exact_is_independent.
Print Assumptions a_failed_row_refuses_gather.
