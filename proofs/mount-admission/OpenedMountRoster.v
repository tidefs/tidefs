(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool Arith.PeanoNat.

(* Each tuple denotes a Pool identity, topology, or selected leaf identity.
   The runtime compares the roster in assembly order, including each
   selected leaf's path and identity. *)
Section Mount.
  Context {identity : Type}.
  Variable equal : identity -> identity -> bool.
  Hypothesis equal_exact : forall a b, equal a b = true -> a = b.

  Definition accept (checks : list (identity * identity)) :=
    forallb (fun pair => equal (fst pair) (snd pair)) checks.

  Definition writes_labels verified readonly checks :=
    verified && negb readonly && accept checks.

  Theorem activation_requires_every_opened_identity verified readonly checks expected opened :
    writes_labels verified readonly checks = true ->
    In (expected, opened) checks -> expected = opened.
  Proof.
    unfold writes_labels, accept. rewrite !andb_true_iff.
    intros [_ Matches] Present. apply forallb_forall with (x := (expected, opened)) in Matches;
      [now apply equal_exact|exact Present].
  Qed.

  Theorem a_single_mismatched_label_refuses_before_activation verified readonly checks expected opened :
    In (expected, opened) checks -> expected <> opened ->
    writes_labels verified readonly checks = false.
  Proof.
    intros Present Different. destruct (writes_labels verified readonly checks) eqn:Writes;
      [exfalso; apply Different; eapply activation_requires_every_opened_identity; eassumption|reflexivity].
  Qed.
End Mount.

(* The launcher identity must agree with the foreground scan before that
   scan's identity can be used to acquire a Pool claim. *)
Section Launch.
  Context {PoolId : Type}.
  Variable equal : PoolId -> PoolId -> bool.
  Hypothesis equal_exact : forall a b, equal a b = true -> a = b.

  Definition launch_claim (selected : option PoolId) (scanned admitted : PoolId) :=
    (match selected with Some id => equal id scanned | None => true end) &&
    equal scanned admitted.

  Theorem background_claim_needs_the_launcher_identity selected scanned admitted :
    launch_claim (Some selected) scanned admitted = true -> selected = admitted.
  Proof.
    unfold launch_claim. rewrite andb_true_iff.
    intros [Scan Admit]. apply equal_exact in Scan, Admit. congruence.
  Qed.

  Print Assumptions background_claim_needs_the_launcher_identity.
End Launch.

(* The launcher can refuse a known-short backing from discovery. Passing
   this check alone does not grant custody or authorize the child. *)
Definition member_capacities_fit (sizes : list (nat * nat)) :=
  forallb (fun size => Nat.leb (snd size) (fst size)) sizes.

Lemma short_member_refuses_capacity_admission sizes actual declared :
  In (actual, declared) sizes -> actual < declared ->
  member_capacities_fit sizes = false.
Proof.
  intros Present Short. unfold member_capacities_fit.
  destruct (forallb _ sizes) eqn:Fits; [|reflexivity].
  apply forallb_forall with (x := (actual, declared)) in Fits; [|exact Present].
  cbn in Fits. apply Nat.leb_gt in Short. congruence.
Qed.

Theorem short_discovery_member_refuses_background_launch sizes actual declared :
  In (actual, declared) sizes -> actual < declared ->
  member_capacities_fit sizes = false.
Proof. apply short_member_refuses_capacity_admission. Qed.

(* Discovery can fit even when the handles opened by the importer do not.
   Only the retained sizes can pass this gate before acquiring the claim. *)
Definition can_claim_opened_members retained disjoint :=
  disjoint && member_capacities_fit retained.

Theorem short_opened_member_refuses_import_claim retained disjoint actual declared :
  In (actual, declared) retained -> actual < declared ->
  can_claim_opened_members retained disjoint = false.
Proof.
  intros Present Short. unfold can_claim_opened_members.
  rewrite (short_member_refuses_capacity_admission retained actual declared Present Short).
  now rewrite andb_false_r.
Qed.

Print Assumptions short_discovery_member_refuses_background_launch.
Print Assumptions short_opened_member_refuses_import_claim.

(* The adapter supplies the verified handle, not the result of a second
   lookup by path. Assume the held handle still refers to the same medium
   while ownership is retained. Root validation is an independent step. *)
Section MemberRead.
  Context {Handle Path Root : Type}.
  Variable read_root : Handle -> option Root.

  Definition admitted_read (held : option Handle) (_ : Path -> option Handle) :=
    match held with
    | Some handle => read_root handle
    | None => None
    end.

  Theorem held_read_ignores_path_replacement held before after :
    admitted_read held before = admitted_read held after.
  Proof. reflexivity. Qed.

  Theorem selected_root_requires_held_member held paths root :
    admitted_read held paths = Some root ->
    exists handle, held = Some handle /\ read_root handle = Some root.
  Proof. destruct held; simpl; intros H; [eexists; eauto|discriminate]. Qed.
End MemberRead.

(* Discovery and retained admission can resolve different objects. Only
   the kind obtained from the opened descriptor can authorize label I/O. *)
Inductive member_kind := RegularFile | BlockDevice | OtherFile.
Definition admits_opened_member (_ : member_kind) (opened : member_kind) :=
  match opened with RegularFile | BlockDevice => true | OtherFile => false end.

Theorem non_member_replacement_never_authorizes_label_io discovered :
  admits_opened_member discovered OtherFile = false.
Proof. reflexivity. Qed.

(* An explicit request may select an existing Pool owner only if its
   reopened members match discovery, regardless of the owner operation. *)
Section ExplicitLivePoolRequest.
  Context {Member : Type}.
  Variable equal : Member -> Member -> bool.
  Hypothesis equal_exact : forall a b, equal a b = true -> a = b.

  Definition accepts_opened_member geometry selected opened :=
    geometry && match opened with
                | Some member => equal selected member
                | None => false
                end.

  Theorem blank_opened_member_refuses_live_pool_request geometry selected :
    accepts_opened_member geometry selected None = false.
  Proof. now destruct geometry. Qed.

  Theorem explicit_live_pool_request_matches_opened_member geometry selected opened :
    accepts_opened_member geometry selected (Some opened) = true -> selected = opened.
  Proof. unfold accepts_opened_member. rewrite andb_true_iff. intros [_ H]. now apply equal_exact. Qed.

  (* Selected-label checks do not authorize attach on their own. The same
     reopened-member gate runs before live routing and standalone recovery. *)
  Definition admits_explicit_block_attach selected_ok geometry selected opened :=
    selected_ok && accepts_opened_member geometry selected opened.

  Theorem blank_opened_member_denies_block_attach selected_ok geometry selected :
    admits_explicit_block_attach selected_ok geometry selected None = false.
  Proof. unfold admits_explicit_block_attach.
    rewrite blank_opened_member_refuses_live_pool_request. apply andb_false_r. Qed.
End ExplicitLivePoolRequest.

Print Assumptions blank_opened_member_refuses_live_pool_request.
Print Assumptions explicit_live_pool_request_matches_opened_member.
Print Assumptions blank_opened_member_denies_block_attach.

(* Offline inspection consumes the selected opened roster, but does not
   have the serving carrier's authority to read a split receipt ceiling. *)
Section ExportedRosterRead.
  Context {Handle Path Root : Type}.
  Variable read_root : list Handle -> option Root.

  Definition inspect_roster (exported exact split : bool) (held : list Handle)
      (_ : Path -> option Handle) :=
    if exported && exact && negb split then read_root held else None.

  Theorem offline_split_refuses exported exact held paths :
    inspect_roster exported exact true held paths = None.
  Proof. destruct exported, exact; reflexivity. Qed.

  Theorem offline_roster_read_ignores_path_replacement exported exact split held before after :
    inspect_roster exported exact split held before =
    inspect_roster exported exact split held after.
  Proof. reflexivity. Qed.
End ExportedRosterRead.

(* One local writer keeps the admitted roster until all serving stops.
   Path lookup is allowed before admission but provides no write authority
   after it. Failure to close or verify the export retains the Pool claim. *)
Section MemberWriter.
  Context {Member Path : Type}.

  Definition admitted_targets (held : list Member) (_ : Path -> option Member) (owned : bool) :=
    if owned then held else nil.

  Definition can_release (stopped labels_verified : bool) := stopped && labels_verified.

  Theorem writer_uses_only_admitted_members held paths owned member :
    In member (admitted_targets held paths owned) -> owned = true /\ In member held.
  Proof. destruct owned; simpl; tauto. Qed.

  Theorem writer_targets_do_not_change_on_path_replacement held before after owned :
    admitted_targets held before owned = admitted_targets held after owned.
  Proof. reflexivity. Qed.

  Theorem release_requires_stop_and_verified_export stopped labels_verified :
    can_release stopped labels_verified = true -> stopped = true /\ labels_verified = true.
  Proof. apply andb_true_iff. Qed.
End MemberWriter.
