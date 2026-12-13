(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.Bool Lists.List Lia.
Import ListNotations.

(* Absolute, nonwrapping positions. Physical space is bounded: the slot
   at [seq mod capacity] is rewritten only after all recovery choices
   have checkpointed the operation that used to occupy that slot. *)
Definition room (low next capacity : nat) :=
  (0 <? capacity) && (low <=? next) && (next - low <? capacity).

Lemma reserve_window low next capacity : room low next capacity = true <->
  0 < capacity /\ low <= next /\ next < low + capacity.
Proof. unfold room. rewrite !andb_true_iff, !Nat.ltb_lt, Nat.leb_le. lia. Qed.

Lemma write_preserves_live_slots low next capacity seq :
  room low next capacity = true -> low <= seq < next ->
  seq mod capacity <> next mod capacity.
Proof.
  rewrite reserve_window. intros [C [L H]] InWindow Equal.
  pose proof (Nat.div_mod seq capacity ltac:(lia)) as A.
  pose proof (Nat.div_mod next capacity ltac:(lia)) as B.
  rewrite Equal in A. destruct (Nat.lt_trichotomy (next / capacity) (seq / capacity)) as [D|[D|D]].
  - assert (capacity * (next / capacity) + capacity <= capacity * (seq / capacity)).
    { replace (capacity * (next / capacity) + capacity) with (capacity * S (next / capacity)) by lia.
      apply Nat.mul_le_mono_l. lia. }
    lia.
  - rewrite D in B. lia.
  - assert (capacity * (seq / capacity) + capacity <= capacity * (next / capacity)).
    { replace (capacity * (seq / capacity) + capacity) with (capacity * S (seq / capacity)) by lia.
      apply Nat.mul_le_mono_l. lia. }
    lia.
Qed.

Section Replay.
Context {State Write : Type} (apply_write : State -> Write -> State).
Definition apply_all := fold_left apply_write.

(* The recovered root's checkpoint accounts for exactly the prefix before c.
   The readable log retains the tail after low. Nothing may be trimmed based
   solely on the latest root: any still-selectable checkpoint must be >= low. *)
Definition restart start (log : list Write) low c :=
  apply_all (skipn (c - low) (skipn low log)) (apply_all (firstn c log) start).

Theorem restart_exact start log low c : low <= c ->
  restart start log low c = apply_all log start.
Proof.
  intros H. unfold restart, apply_all. rewrite skipn_skipn.
  replace (c - low + low) with c by lia.
  rewrite <- (fold_left_app apply_write (firstn c log) (skipn c log) start).
  now rewrite firstn_skipn.
Qed.

(* Crash can preserve an entire unacknowledged batch, but must preserve
   every acknowledged one. Recovery has the same result regardless of where
   any retained checkpoint split that stable prefix. *)
Theorem ack_survives start log low checkpoint ack stable :
  low <= checkpoint -> checkpoint <= stable -> ack <= stable -> stable <= length log ->
  restart start (firstn stable log) low checkpoint =
  apply_all (skipn ack (firstn stable log)) (apply_all (firstn ack log) start).
Proof.
  intros L C A N. rewrite (restart_exact start (firstn stable log) low checkpoint L).
  unfold apply_all. rewrite <- (fold_left_app apply_write (firstn ack log) (skipn ack (firstn stable log)) start).
  rewrite <- (firstn_skipn ack (firstn stable log)) at 1.
  rewrite firstn_firstn. replace (Nat.min ack stable) with ack by lia. reflexivity.
Qed.

(* Checkpointing over the same stable prefix is idempotent on ordered data
   writes, including overlapping writes. This does not assume an individual
   write commutes with another or is idempotent in the wrong sequence. *)
Theorem restart_after_checkpoint start log low c next :
  low <= c -> c <= next -> next <= length log ->
  restart start log low c = restart start log low next.
Proof. intros. now rewrite !restart_exact by lia. Qed.
End Replay.

(* An exact serial check rejects old content in the right physical slot.
   The owner also authenticates member, epoch, binding, payload and framing. *)
Definition eligible (expected serial : nat) (authentic : bool) :=
  authentic && (serial =? expected).

Theorem eligible_exact expected serial authentic : eligible expected serial authentic = true <->
  authentic = true /\ serial = expected.
Proof. unfold eligible. now rewrite andb_true_iff, Nat.eqb_eq. Qed.

Definition may_ack written synced exact : bool := written && synced && exact.
Theorem may_ack_exact w s e : may_ack w s e = true <-> w = true /\ s = true /\ e = true.
Proof. unfold may_ack. rewrite !andb_true_iff. tauto. Qed.

(* The cold scanner advances only through a prefix for the exact base. It
   rejects any authentic later record following a missing slot. *)
Definition accepts_slot (gap : bool) := negb gap.
Theorem no_record_after_gap gap : accepts_slot gap = true -> gap = false.
Proof. now destruct gap. Qed.

(* Read failure is not absence. The surviving image must have passed
   authentication for this exact position and base. [OrdinaryError] is
   never repairable. Two readable conflicting images are not resolved here. *)
Inductive observation := Missing | Current (image : nat) | MediaError | OrdinaryError.
Definition repair_source (recover : bool) (a b : observation) : option nat :=
  if recover then
    match a, b with
    | MediaError, Current image | Current image, MediaError => Some image
    | _, _ => None
    end
  else None.
Theorem repair_requires_exact_mate recover a b image :
  repair_source recover a b = Some image <->
  recover = true /\
  ((a = MediaError /\ b = Current image) \/ (a = Current image /\ b = MediaError)).
Proof. destruct recover, a, b; simpl; intuition congruence. Qed.

(* Proposed shared-log rule for the first uncovered position after a verified
   prefix. Current denotes an entire bound record. Stage is not authority to
   serve: the rest of the scan, any repair and replay must still succeed. *)
Module Tail.
Inductive decision := Finish | Stage (image : nat) | Refuse.

Definition decide (required : bool) (a b : observation) :=
  match a, b with
  | Missing, Missing => if required then Refuse else Finish
  | Current x, Current y => if Nat.eqb x y then Stage x else Refuse
  | Current x, (Missing | MediaError) | (Missing | MediaError), Current x => Stage x
  | _, _ => Refuse
  end.

Theorem finish_exact required a b : decide required a b = Finish <->
  required = false /\ a = Missing /\ b = Missing.
Proof.
  destruct required, a, b; simpl; try destruct (Nat.eqb _ _); intuition congruence.
Qed.

Theorem stage_exact required a b image : decide required a b = Stage image <->
  (a = Current image \/ b = Current image) /\
  (a = Missing \/ a = MediaError \/ a = Current image) /\
  (b = Missing \/ b = MediaError \/ b = Current image).
Proof.
  destruct a as [|x| |], b as [|y| |]; simpl; try destruct required;
    try (destruct (Nat.eqb_spec x y)); intuition congruence.
Qed.

(* After acknowledgement, silent loss can turn an exact copy into the same
   observation as an unused slot. A surviving floor proves the position is
   required but does not restore its payload. Faults may be correlated. *)
Record cut := Cut { left_lost : bool; right_lost : bool; floor : bool }.
Definition after_loss (lost : bool) image := if lost then Missing else Current image.
Definition visible c := negb (left_lost c && right_lost c) || floor c.

Definition protects (choose : bool -> observation -> observation -> decision) cuts :=
  choose false Missing Missing = Finish /\
  forall c image, In c cuts ->
    choose (floor c) (after_loss (left_lost c) image) (after_loss (right_lost c) image) =
      if left_lost c && right_lost c then Refuse else Stage image.

(* Necessity holds even for an arbitrary deterministic scanner with these
   inputs. Sufficiency uses the concrete rule above. *)
Theorem boundary_exact cuts :
  (exists choose, protects choose cuts) <-> forallb visible cuts = true.
Proof.
  rewrite forallb_forall. split.
  - intros [choose [empty keep]] [l r f] admitted.
    specialize (keep (Cut l r f) 0 admitted).
    unfold visible. destruct l, r, f; simpl in *; congruence.
  - intro covered. exists decide. split; [reflexivity|].
    intros [l r f] image admitted. specialize (covered _ admitted).
    unfold visible in covered. destruct l, r, f; simpl in *;
      try discriminate; now rewrite ?Nat.eqb_refl.
Qed.

Corollary hidden_ack_impossible cuts : In (Cut true true false) cuts ->
  ~ exists choose, protects choose cuts.
Proof.
  intros hide safe. rewrite boundary_exact, forallb_forall in safe.
  specialize (safe _ hide). discriminate.
Qed.
End Tail.

(* During repair only the unreadable copy can be written. Its progress
   confers no authority to fold until stability and exact readback. The
   verified source is still available at each modeled cut. *)
Inductive repair_stage := BeforeRepair | StoredRepair | StableRepair | VerifiedRepair.
Definition replay_after (stage : repair_stage) : bool :=
  match stage with VerifiedRepair => true | _ => false end.
Definition retained_source (exact : nat) (_ : repair_stage) := Current exact.
Theorem repair_never_overwrites_source exact stage : retained_source exact stage = Current exact.
Proof. reflexivity. Qed.
Theorem replay_requires_confirmed_repair stage : replay_after stage = true <-> stage = VerifiedRepair.
Proof. now destruct stage. Qed.

Definition position (base limit index : nat) := (base mod 2) * limit + index.
Theorem within_window base limit index : index < limit -> position base limit index < 2 * limit.
Proof.
  unfold position. pose proof (Nat.mod_upper_bound base 2 ltac:(discriminate)) as B.
  intros I. destruct (base mod 2) as [|[|r]]; simpl; lia.
Qed.
Theorem same_base_unique base limit i j : position base limit i = position base limit j -> i = j.
Proof. unfold position; lia. Qed.
Theorem adjacent_window_distinct base limit i j : i < limit -> j < limit ->
  position base limit i <> position (S base) limit j.
Proof.
  unfold position. intros I J; pose proof (Nat.mod_upper_bound base 2 ltac:(discriminate)) as B.
  replace (S base) with (base + 1) by lia. rewrite (Nat.Div0.add_mod base 1 2).
  destruct (base mod 2) as [|[|r]]; try lia; simpl; lia.
Qed.

From Stdlib Require Import Strings.String.
Local Open Scope string_scope.
Definition rust_slot := "!gap".
Definition rust_intent_offset := "START + ((g % 2) * LIMIT as u64 + n as u64) * SLOT as u64".
Redirect "intent-accept-slot" Eval vm_compute in rust_slot.
Redirect "intent-offset" Eval vm_compute in rust_intent_offset.

(* The adapter reports success for one step only after the actual operation
   succeeds. An exact read after the barrier compares the whole slot image.
   Keeping the same stable prefix on failure is not retry authority: the
   owner fences and a fresh reader rederives the recoverable prefix. *)
Inductive Step := StoreBackup | StorePrimary | Stabilize | CheckBackup | CheckPrimary.
Definition publication := [StoreBackup; StorePrimary; Stabilize; CheckBackup; CheckPrimary].

Fixpoint accepted_prefix (success : Step -> bool) (steps : list Step) : list Step :=
  match steps with
  | nil => nil
  | step :: rest => if success step then step :: accepted_prefix success rest else nil
  end.

Definition receipt success := Nat.eqb (List.length (accepted_prefix success publication)) 5.
Definition acknowledged next success := if receipt success then S next else next.

Theorem publication_receipt_exact success : receipt success = true <->
  success StoreBackup = true /\ success StorePrimary = true /\
  success Stabilize = true /\ success CheckBackup = true /\ success CheckPrimary = true.
Proof.
  unfold receipt, publication; simpl.
  destruct (success StoreBackup), (success StorePrimary), (success Stabilize),
    (success CheckBackup), (success CheckPrimary); simpl; intuition discriminate.
Qed.

Theorem failed_publication_keeps_acknowledged next success step :
  In step publication -> success step = false -> acknowledged next success = next.
Proof.
  intros _ Failure. unfold acknowledged. destruct (receipt success) eqn:E; [|reflexivity].
  apply publication_receipt_exact in E. destruct step; intuition congruence.
Qed.

(* A running owner only appends after reading both exact images of every
   acknowledged record in the held prefix. These booleans stand for actual
   reads and full-byte comparisons, not cached results or hardware guarantees.
   False means no publication attempt; the caller must fence. *)
Definition exact_pair (copies : bool * bool) := fst copies && snd copies.
Definition live_append prefix (success : Step -> bool) : option bool :=
  if forallb exact_pair prefix then Some (receipt success) else None.

Theorem live_append_checks_entire_prefix prefix success checked :
  live_append prefix success = Some checked ->
  (forall copies, In copies prefix -> fst copies = true /\ snd copies = true) /\
  checked = receipt success.
Proof.
  unfold live_append. destruct (forallb exact_pair prefix) eqn:E; try discriminate.
  intros H; inversion H. split; [|reflexivity].
  rewrite forallb_forall in E. intros copies I. specialize (E copies I).
  now apply andb_true_iff in E.
Qed.

Theorem lost_prefix_copy_refuses_before_store prefix success copies :
  In copies prefix -> (fst copies = false \/ snd copies = false) ->
  live_append prefix success = None.
Proof.
  intros I Bad. destruct (live_append prefix success) eqn:E; auto.
  apply live_append_checks_entire_prefix in E as [Held _].
  specialize (Held copies I). intuition congruence.
Qed.

Theorem publication_prefix_order success :
  exists tail, List.app (accepted_prefix success publication) tail = publication.
Proof.
  assert (forall steps, exists tail, List.app (accepted_prefix success steps) tail = steps) as P.
  { induction steps as [|s rest [tail IH]].
    - exists nil. reflexivity.
    - simpl. destruct (success s).
      + exists tail. simpl. now rewrite IH.
      + exists (s :: rest). reflexivity. }
  apply P.
Qed.

(* The held native writer grants a bounded whole-prefix checkpoint before
   writing a new intent. If it cannot grant the proposed prefix, only the
   old prefix may be folded; the new intent is not acknowledged. At a full
   window the successfully sealed old prefix becomes the immutable base for
   every subsequent append. No unsealed stage changes the selected base. *)
Definition native_grant (count frames free credits : nat) :=
  (Nat.ltb count 24) && (Nat.leb frames free) && (Nat.leb frames credits).

Theorem native_grant_reserves_prefix count frames free credits :
  native_grant count frames free credits = true <->
  count < 24 /\ frames <= free /\ frames <= credits.
Proof. unfold native_grant. rewrite !andb_true_iff, !Nat.leb_le, Nat.ltb_lt. tauto. Qed.

Theorem native_full_window_never_appends frames free credits :
  native_grant 24 frames free credits = false.
Proof. reflexivity. Qed.

Section NativeOverlay.
Context {S W : Type} (step : S -> W -> S).
Definition native_visible (base : S) (prefix : list W) := fold_left step prefix base.

Theorem native_checkpoint_keeps_order base prefix tail :
  native_visible (native_visible base prefix) tail =
  native_visible base (List.app prefix tail).
Proof. unfold native_visible. now rewrite fold_left_app. Qed.

Theorem native_failed_checkpoint_keeps_visibility base prefix :
  native_visible base prefix = native_visible (native_visible base prefix) [].
Proof. reflexivity. Qed.
End NativeOverlay.

(* Sparse file reads and materialized blank slots give the same image to
   the intent scanner. No physical allocation fact is selection authority. *)
Definition fresh_slot (allocated : bool) : list nat :=
  if allocated then repeat 0 8192 else repeat 0 8192.
Theorem blank_slot_is_allocation_independent placement :
  fresh_slot placement = fresh_slot false.
Proof. now destruct placement. Qed.

(* Initialization covers exactly the two complete banks, never redo or the
   allocator arena. This arithmetic abstracts bytes as whole intent slots. *)
Theorem fresh_slot_inside_intents base n : n < 24 -> position base 24 n < 48.
Proof. apply within_window. Qed.

(* The admin operation is issued under the held native writer and runs in
   the same serialized stream as block requests. There is no concurrent
   intent append during a fold. A returned success is a clean boundary for
   that prefix only. The caller must stop further writes for clean unload.
   [sealed] stands for the verified RedoSeal receipt, not a local sync. *)
Section NativeAdminCheckpoint.
Context {S W : Type} (step : S -> W -> S).
Inductive checkpoint_action := BarrierOnly | FoldWindow.
Definition admin_checkpoint (action : checkpoint_action) (sealed : bool)
    (base : S) (prefix : list W) : S * list W :=
  match action, sealed with
  | FoldWindow, true => (native_visible step base prefix, [])
  | _, _ => (base, prefix)
  end.

Theorem native_admin_checkpoint_exact base prefix :
  admin_checkpoint FoldWindow true base prefix =
  (native_visible step base prefix, []).
Proof. reflexivity. Qed.

Theorem native_admin_checkpoint_uncertain_never_retires base prefix :
  admin_checkpoint FoldWindow false base prefix = (base, prefix).
Proof. reflexivity. Qed.

Theorem native_barrier_never_retires base prefix sealed :
  admin_checkpoint BarrierOnly sealed base prefix = (base, prefix).
Proof. now destruct sealed. Qed.
End NativeAdminCheckpoint.

(* The native block flush is not a checkpoint. Under the ordered worker
   and exclusive lower writer, confirm both exact images of every held
   intent before issuing the existing barrier. [sync_ok] denotes its
   actual result; no path here stores frames or retires the held window. *)
Inductive NativeFlush := RefusePrefix | RefuseSync | FlushStable.

Definition native_block_flush prefix sync_ok :=
  if forallb exact_pair prefix then
    if sync_ok : bool then FlushStable else RefuseSync
  else RefusePrefix.

Theorem native_flush_refuses_without_sync prefix sync_ok copies :
  In copies prefix -> (fst copies = false \/ snd copies = false) ->
  native_block_flush prefix sync_ok = RefusePrefix.
Proof.
  intros I Bad. unfold native_block_flush.
  destruct (forallb exact_pair prefix) eqn:E; [|reflexivity].
  rewrite forallb_forall in E. specialize (E copies I).
  unfold exact_pair in E. apply andb_true_iff in E. intuition congruence.
Qed.

Theorem native_flush_success_requires_exact_prefix_and_barrier prefix sync_ok :
  native_block_flush prefix sync_ok = FlushStable ->
  sync_ok = true /\ (forall copies, In copies prefix -> exact_pair copies = true).
Proof.
  unfold native_block_flush.
  destruct (forallb exact_pair prefix) eqn:E; try discriminate.
  destruct sync_ok; try discriminate.
  now rewrite forallb_forall in E.
Qed.

Definition native_flush_fenced result :=
  match result with FlushStable => false | _ => true end.

Theorem native_flush_failure_fences prefix sync_ok :
  native_block_flush prefix sync_ok <> FlushStable ->
  native_flush_fenced (native_block_flush prefix sync_ok) = true.
Proof. now destruct (native_block_flush prefix sync_ok). Qed.

Print Assumptions native_flush_refuses_without_sync.
Print Assumptions native_flush_success_requires_exact_prefix_and_barrier.
Print Assumptions native_flush_failure_fences.

(* Once the held root and requested base bytes are authenticated, a read
   outside the pending writes can return those bytes alone. A read that uses
   pending bytes must first confirm the same base and the whole live prefix.
   [confirm] represents exact fresh reads of both copies of every held slot,
   using the same Pair check as live append and fold under the owner lock. *)
Definition live_overlay_with {A R : Type}
    (branch : A -> R -> R -> R) (check : A -> R -> R)
    affects base confirm overlay unchanged :=
  branch affects (check base (check confirm overlay)) unchanged.

Section ReadOverlay.
Context {E V : Type}.
Definition live_overlay affects (base confirm : E + unit) (overlay : V) unchanged :=
  live_overlay_with (fun a yes no => match a with inr _ => yes | inl _ => no end)
    (fun a next => match a with inl e => inl e | inr _ => next end)
    affects base confirm (inr overlay) (inr unchanged).

Theorem live_overlay_exact witness base confirm (overlay unchanged visible : V) :
  live_overlay (inr witness) base confirm overlay unchanged = inr visible <->
  base = inr tt /\ confirm = inr tt /\ visible = overlay.
Proof.
  unfold live_overlay, live_overlay_with.
  destruct base as [e|[]], confirm as [e'|[]]; simpl; intuition congruence.
Qed.

Theorem live_overlay_refuses_before_visible witness (e : E) base confirm (overlay unchanged : V) :
  (base = inl e \/ base = inr tt /\ confirm = inl e) ->
  live_overlay (inr witness) base confirm overlay unchanged = inl e.
Proof. unfold live_overlay, live_overlay_with; intros [->|[-> ->]]; reflexivity. Qed.

Theorem live_overlay_disjoint (skip : E) base confirm (overlay unchanged : V) :
  live_overlay (inl skip) base confirm overlay unchanged = inr unchanged.
Proof. reflexivity. Qed.
End ReadOverlay.

Definition overlap start stop first last :=
  (start <? stop)%nat && (first <? stop)%nat && (start <? last)%nat.

Theorem live_overlay_intersects start stop first last :
  overlap start stop first last = true <-> start < stop /\ first < stop /\ start < last.
Proof. unfold overlap; rewrite !andb_true_iff, !Nat.ltb_lt; tauto. Qed.

Definition live_overlay_code :=
  live_overlay_with (fun a yes _=>"if "++a++" { "++yes++" }") (fun before after=>before++" "++after)
  "affects" "if self.base != base { return Err(Error::InvalidVolumeIntent); }"
  "self.confirm_held(reader)?;" "self.overlay(offset, bytes);" "".

Set Printing Width 2000.
Redirect "intent-read-overlay" Eval vm_compute in live_overlay_code.
