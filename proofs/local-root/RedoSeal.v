(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia String.
Import ListNotations.

(* A writer never starts a second candidate without confirming the first or
   recovering under exclusive custody. Hash equality denotes exact bytes.
   Filesystem/barrier contract: returning success stabilizes both seals and
   every admitted frame; retiring a root cannot alter the prior protected two. *)
Definition slots := 3%nat.
Definition slot (g:nat) := (g mod slots)%nat.
Theorem next_slot_disjoint g : slot (S g) <> slot g /\ slot (S (S g)) <> slot g.
Proof.
  unfold slot, slots.
  pose proof (Nat.mod_upper_bound g 3 ltac:(discriminate)) as B.
  assert (Cases: g mod 3 = 0 \/ g mod 3 = 1 \/ g mod 3 = 2) by lia.
  split.
  - replace (S g) with (g + 1)%nat by lia.
    rewrite (Nat.Div0.add_mod g 1 3).
    destruct Cases as [H|[H|H]]; rewrite H; vm_compute; discriminate.
  - replace (S (S g)) with (g + 2)%nat by lia.
    rewrite (Nat.Div0.add_mod g 2 3).
    destruct Cases as [H|[H|H]]; rewrite H; vm_compute; discriminate.
Qed.

(* Whole-copy validation, not a combination of a valid header on one side
   and valid payload on the other. The exact payload is checked before the
   canonical graph walker can select that generation. *)
Definition complete := andb.
Definition select g hp dp hb db :=
  if orb (complete hp dp) (complete hb db) then S g else g.
Theorem exact_successor g hp dp hb db : select g hp dp hb db = S g <->
  (hp = true /\ dp = true) \/ (hb = true /\ db = true).
Proof. unfold select, complete; destruct hp,dp,hb,db; simpl; intuition (try discriminate; lia). Qed.
Theorem partial_copies_keep_prior g hp hb : select g hp false hb false = g.
Proof. now destruct hp,hb. Qed.
Theorem confirmed_survives g : select g true true true true = S g.
Proof. reflexivity. Qed.
Theorem either_matching_seal_suffices g h d :
  select g true true h d = S g /\ select g h d true true = S g.
Proof. now destruct h,d. Qed.

(* An unreadable backup body is not evidence that a successor was never
   committed. Its exact matching header lets the cold scanner use the
   primary only if the entire primary body verifies. Otherwise refuse, not
   select an older generation. A different or absent header cannot qualify. *)
Definition cold_after_backup_eio same_header primary_exact :=
  if andb same_header primary_exact then Some true else None.

Theorem cold_after_backup_eio_requires_exact_primary same_header primary_exact :
  cold_after_backup_eio same_header primary_exact = Some true <->
  same_header = true /\ primary_exact = true.
Proof. unfold cold_after_backup_eio; destruct same_header, primary_exact;
  intuition discriminate. Qed.

Theorem unreadable_payloads_never_select_an_older_root same_header :
  cold_after_backup_eio same_header false = None.
Proof. now destruct same_header. Qed.

(* A cold arena read can use the existing redo lookup. Neither a matching
   generation alone nor an exact row outside a verified package supplies
   a frame. Restoring it before writable takeover still needs a stable
   store and exact readback. A held writer does not take this path. *)
Definition cold_arena_substitute cold generation row package :=
  forallb (fun x => x) [cold; generation; row; package].
Definition cold_arena_restored cold generation row package stable exact :=
  cold_arena_substitute cold generation row package && stable && exact.

Theorem cold_arena_io_fallback_needs_exact_binding cold generation row package :
  cold_arena_substitute cold generation row package = true <->
  cold = true /\ generation = true /\ row = true /\ package = true.
Proof. unfold cold_arena_substitute; cbn. now rewrite !andb_true_iff. Qed.

Theorem cold_arena_restore_requires_readback cold g row package stable :
  cold_arena_restored cold g row package stable false = false.
Proof. unfold cold_arena_restored; now rewrite andb_false_r. Qed.

Local Open Scope string_scope.
Definition rust_offset_with {A:Type} (place:A->A->A) start ring := place start ring.
Definition rust_offset := rust_offset_with
 (fun start ring => "(" ++ start ++ " + SLOT_BLOCKS * (g.get() % " ++ ring ++ ")) * BLOCK") "START_BLOCK" "SLOTS".
Redirect "redo-offset" Eval vm_compute in rust_offset.

Definition rust_slots := if Nat.eqb slots 3 then "3" else "model slot count changed without updating the bound".
Redirect "redo-slots" Eval vm_compute in rust_slots.

(* A crash may persist any submitted sector before its barrier. A successful
   prepare stabilizes the exact backup package and arena; neither later
   primary submission nor a crash rolls that barrier back. With no rows the
   authenticated primary is already a complete copy: its referenced graph
   was verified and made stable by the caller before entering publication. *)
Inductive seal_step := StoreBackup | PrepareBody | StorePrimary | StabilizePair.
Definition seal_steps (has_body : bool) :=
  (StoreBackup :: (if has_body then [PrepareBody] else []) ++
   [StorePrimary; StabilizePair])%list.
Definition issued_primary has_body backup prepare := backup && (negb has_body || prepare).
Definition seal_receipt has_body backup prepare primary barrier verify_b verify_p :=
  issued_primary has_body backup prepare && primary && barrier && verify_b && verify_p.

Theorem seal_receipt_exact body backup prepare primary barrier verify_b verify_p :
  seal_receipt body backup prepare primary barrier verify_b verify_p = true <->
  backup = true /\ (body = false \/ prepare = true) /\ primary = true /\
  barrier = true /\ verify_b = true /\ verify_p = true.
Proof. unfold seal_receipt, issued_primary. rewrite !andb_true_iff, orb_true_iff, negb_true_iff. tauto. Qed.

Theorem cut_after_backup_can_select_without_receipt g :
  seal_receipt true true true false false false false = false /\
  select g false false true true = S g.
Proof. split; reflexivity. Qed.

Theorem cut_inside_backup_preserves_prior g :
  seal_receipt true false false false false false false = false /\
  select g false false true false = g.
Proof. split; reflexivity. Qed.

Definition rust_seal_step s :=
  match s with
  | StoreBackup => "port.store(backup, package).map_err(SealError::Io)?; "
  | PrepareBody => "port.stabilize().map_err(SealError::Io)?; "
  | StorePrimary => "port.store(primary, header).map_err(SealError::Io)?; "
  | StabilizePair => "port.stabilize().map_err(SealError::Io)?; "
  end%string.

Definition rust_seal :=
  match seal_steps false, seal_steps true with
  | b :: rest, _ :: prep :: _ =>
      ("{ " ++ rust_seal_step b ++ "if n != 0 { " ++ rust_seal_step prep ++ "} " ++
       String.concat "" (List.map rust_seal_step rest) ++ "}")%string
  | _, _ => "invalid redo steps"%string
  end.
Redirect "redo-publish" Eval vm_compute in rust_seal.

(* The same one-row package used for a recycled takeover allocator binds
   the physical slot and its exact bytes. Staging into a slot not marked by
   either graph leaves every previously reachable location untouched. *)
Theorem stage_rescue_allocator_preserves_retained
    (read : nat -> nat) (marked : nat -> bool) s replacement :
  marked s = false ->
  forall p, marked p = true ->
    (if Nat.eqb p s then replacement else read p) = read p.
Proof.
  intros F p T. destruct (Nat.eqb_spec p s) as [->|N]; congruence.
Qed.

(* One unreadable header is not a blank slot. Exclusive cold takeover may
   repair at that slot only when its intact whole copy is the highest
   selected root, equals the caller's exact pin, and links to the predecessor.
   A missing mate, a second read error or a pin to an older root cannot
   authorize repair. The scan verifies complete copies before ranking them. *)
Definition cold_header_repair single same_slot exact linked :=
  forallb (fun x => x) [single; same_slot; exact; linked].

Theorem cold_header_repair_requires_pinned_tip single same_slot exact linked :
  cold_header_repair single same_slot exact linked = true <->
  single = true /\ same_slot = true /\ exact = true /\ linked = true.
Proof. unfold cold_header_repair; cbn. now rewrite !andb_true_iff. Qed.

Theorem cold_header_refuses_fallback single exact linked :
  cold_header_repair single false exact linked = false /\
  cold_header_repair single true false linked = false.
Proof. now destruct single. Qed.

(* A complete primary header is acknowledgment evidence. Its body may be
   lost to subsequent media damage; that is never permission to roll back.
   A lone incomplete backup can be a cut inside the first store. *)
Definition lost_primary_seal primary_header primary_body matching_backup :=
  primary_header && negb (primary_body || matching_backup).

(* An authenticated primary must have been submitted, which requires the
   first barrier to succeed when rows are present. A pure crash can retain
   an arbitrary subset of unstabilized data, not discard stabilized data. *)
Theorem ordered_cut_cannot_lose_body body backup prepared primary arena_body matching_backup :
  (primary = true -> issued_primary body backup prepared = true) ->
  (body = false -> arena_body = true) ->
  (prepared = true -> matching_backup = true) ->
  lost_primary_seal primary arena_body matching_backup = false.
Proof.
  intros issued empty stable. destruct primary, body; cbn in *; try reflexivity.
  - specialize (issued eq_refl). apply andb_true_iff in issued as [_ H].
    now rewrite (stable H), orb_true_r.
  - now rewrite (empty eq_refl).
Qed.

Theorem primary_without_recoverable_body_is_lost :
  lost_primary_seal true false false = true.
Proof. reflexivity. Qed.

Theorem incomplete_backup_without_primary_is_not_lost :
  lost_primary_seal false false false = false.
Proof. reflexivity. Qed.

(* The expired third slot is outside the two-root recovery set. *)
Definition lost_retained_seal lost complete_tip :=
  Nat.leb (Nat.pred complete_tip) lost.

Theorem no_fallback_past_lost_seal lost complete_tip :
  Nat.pred complete_tip <= lost -> lost_retained_seal lost complete_tip = true.
Proof. apply Nat.leb_le. Qed.

Theorem expired_seal_loss_is_outside_recovery lost complete_tip :
  lost < Nat.pred complete_tip -> lost_retained_seal lost complete_tip = false.
Proof. apply Nat.leb_gt. Qed.

(* Only an exact matched header pair binds a localized I/O error to a
   generation. A caller may use the remaining pair only after checking its
   link; the ordered scan does not manufacture a blank slot or a repair. *)
Definition may_ignore_body_error matching_headers fault tip linked :=
  matching_headers && linked && negb (lost_retained_seal fault tip).

Theorem ignore_body_error_requires_expired_linked_pair matching fault tip linked :
  may_ignore_body_error matching fault tip linked = true <->
    matching = true /\ linked = true /\ fault < Nat.pred tip.
Proof.
  unfold may_ignore_body_error, lost_retained_seal.
  rewrite !andb_true_iff, negb_true_iff, Nat.leb_gt. tauto.
Qed.

Theorem highest_body_error_checks_every_earlier fault highest tip :
  fault <= highest -> lost_retained_seal highest tip = false ->
  lost_retained_seal fault tip = false.
Proof. unfold lost_retained_seal. rewrite !Nat.leb_gt. lia. Qed.

Redirect "redo-retained-loss" Eval vm_compute in
  ("fault.get() >= tip.get().saturating_sub(1)"%string).
