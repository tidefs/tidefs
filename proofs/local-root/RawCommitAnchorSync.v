(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool Arith.PeanoNat.

(* One held append-only member. A successful synchronous append establishes
   a durable frontier for the record and verified scan terminator. This is
   the member sync contract, not a proof of the operating system or media.
   Sidecars/replicas stay out of this path, and the final frontier is checked
   after accounting and checksum work under the same mutable owner. *)
Inductive append := Failed | Buffered | Sealed (frontier : nat).
Inductive accounting := Quiet | Wrote | Uncertain.
Inductive completion := Refuse | ReuseAnchor | FullSync.

Definition finish raw observed work anchor :=
  match anchor with
  | Failed => Refuse
  | Buffered => FullSync
  | Sealed frontier =>
      match work with
      | Quiet => if raw && Nat.eqb observed frontier then ReuseAnchor else FullSync
      | _ => FullSync
      end
  end.

Theorem reuse_requires_exact_sealed_frontier raw observed work anchor :
  finish raw observed work anchor = ReuseAnchor <->
    raw = true /\ work = Quiet /\ anchor = Sealed observed.
Proof.
  destruct anchor as [| |frontier], work, raw; simpl;
    try (split; [discriminate | intros (? & ? & ?); discriminate]).
  destruct (observed =? frontier) eqn:frontier_check.
  - apply Nat.eqb_eq in frontier_check. subst. split; auto.
  - split; [discriminate | intros (_ & _ & equality)].
    injection equality as same. subst frontier.
    rewrite Nat.eqb_refl in frontier_check. discriminate.
Qed.

Theorem failed_append_is_never_acknowledged raw observed work :
  finish raw observed work Failed = Refuse.
Proof. reflexivity. Qed.

Theorem accounting_work_keeps_full_sync raw observed frontier work :
  work <> Quiet -> finish raw observed work (Sealed frontier) = FullSync.
Proof. destruct work; simpl; congruence. Qed.

(* The final sync is a bare member barrier, not another Store sync. For the
   accounted case, one successful, synchronous, append-only accounting record
   seals the successor frontier on the same descriptor. No manifest append
   fits this case. Pending in-memory work for the next Store commit does not
   change the bytes protected by this bare member barrier. *)
Inductive accounting_tail := NoWrite | OneSyncedRecord | OtherWork.

Definition reuse_accounting_tail raw observed anchor work :=
  match anchor, work with
  | Sealed frontier, OneSyncedRecord => raw && Nat.eqb observed (S frontier)
  | _, _ => false
  end.

Theorem reuse_requires_one_exact_synced_accounting_record raw observed anchor work :
  reuse_accounting_tail raw observed anchor work = true <->
    raw = true /\ work = OneSyncedRecord /\ anchor = Sealed (Nat.pred observed) /\ observed <> 0.
Proof.
  destruct anchor as [| |frontier], work, raw, observed as [|observed]; simpl;
    try (split; [discriminate | intros (? & ? & ? & ?); congruence]).
  rewrite Nat.eqb_eq. split.
  - intros ->. auto.
  - intros (_ & _ & same & _). now inversion same.
Qed.

Theorem failed_or_unsealed_tail_keeps_full_sync raw observed frontier :
  reuse_accounting_tail raw observed (Sealed frontier) OtherWork = false /\
  reuse_accounting_tail raw observed Buffered OneSyncedRecord = false /\
  reuse_accounting_tail raw observed Failed OneSyncedRecord = false.
Proof. repeat split. Qed.

(* The ordinary root publisher can reuse the verified selector barrier
   only for the fresh receipt that this call selected. The dependency seal
   and both selector writes, syncs and readbacks precede that result. The
   Store still checks the exact frontier and pending work; Pool authority
   checks are required on either completion path. This model assumes the
   member sync semantics, and does not model files, digests, or the kernel. *)
Definition finish_selected_root raw (birth selected observed : nat)
    (work : accounting) verified authority :=
  if verified && authority then
    if raw && (selected =? birth) && (observed =? S birth) then
      match work with Quiet => ReuseAnchor | _ => FullSync end
    else FullSync
  else Refuse.

Theorem selector_reuse_requires_fresh_exact_birth raw birth selected observed work verified authority :
  finish_selected_root raw birth selected observed work verified authority = ReuseAnchor <->
    verified = true /\ authority = true /\ raw = true /\ selected = birth /\ observed = S birth /\ work = Quiet.
Proof.
  unfold finish_selected_root.
  destruct (verified && authority) eqn:auth.
  - apply andb_true_iff in auth as [Hv Ha].
    destruct (raw && (selected =? birth) && (observed =? S birth)) eqn:exact.
    + repeat rewrite andb_true_iff in exact.
      repeat rewrite Nat.eqb_eq in exact.
      destruct work; simpl; intuition congruence.
    + split; [discriminate | intros (_ & _ & Hr & Hs & Hf & _)].
      rewrite Hr, Hs, Hf, !Nat.eqb_refl in exact. discriminate.
  - split; [discriminate | intros (Hv & Ha & _)].
    rewrite Hv, Ha in auth. discriminate.
Qed.

Theorem failed_selector_or_authority_never_finishes raw birth selected observed work :
  (forall authority, finish_selected_root raw birth selected observed work false authority = Refuse) /\
  (forall verified, finish_selected_root raw birth selected observed work verified false = Refuse).
Proof. split; intro bit; destruct bit; reflexivity. Qed.

(* The dependency seal covers only the initial raw member barrier. The
   Store still drains the open group and reports any error it encounters.
   A seal is evidence from this call and this member, not an old frontier
   number that happens to match. Quiet excludes intervening media work,
   including selector repair. A failed dependency seal never enters the drain. *)
Inductive dependency_seal := DependencyFailed | NoSeal | ThisMemberSealed (frontier : nat).
Inductive drain_start := StopBeforeDrain | SyncThenDrain | DrainSealedPrefix.

Definition start_dependency_drain seal raw quiet observed :=
  match seal with
  | DependencyFailed => StopBeforeDrain
  | NoSeal => SyncThenDrain
  | ThisMemberSealed at_frontier =>
      if raw && quiet && (at_frontier =? observed) then DrainSealedPrefix else SyncThenDrain
  end.

Definition finish_dependency_drain start new_barrier_ok drain_ok :=
  match start with
  | StopBeforeDrain => false
  | SyncThenDrain => new_barrier_ok && drain_ok
  | DrainSealedPrefix => drain_ok
  end.

Theorem dependency_drain_reuses_only_exact_seal seal raw quiet observed :
  start_dependency_drain seal raw quiet observed = DrainSealedPrefix <->
    seal = ThisMemberSealed observed /\ raw = true /\ quiet = true.
Proof.
  destruct seal as [| |frontier]; simpl;
    try (split; [discriminate | intros (? & _); discriminate]).
  destruct raw, quiet; simpl;
    try (split; [discriminate | intros (_ & ? & ?); congruence]).
  destruct (frontier =? observed) eqn:E.
  - apply Nat.eqb_eq in E. subst. intuition.
  - split; [discriminate | intros (H & _); inversion H; subst;
      now rewrite Nat.eqb_refl in E].
Qed.

Theorem dependency_drain_never_acknowledges_deferred_commit_failure
    seal raw quiet observed new_barrier_ok :
  finish_dependency_drain (start_dependency_drain seal raw quiet observed)
    new_barrier_ok false = false.
Proof. destruct (start_dependency_drain seal raw quiet observed), new_barrier_ok; reflexivity. Qed.

Theorem dependency_drain_never_acknowledges_failed_seal raw quiet observed drain_ok new_barrier_ok :
  finish_dependency_drain (start_dependency_drain DependencyFailed raw quiet observed)
    new_barrier_ok drain_ok = false.
Proof. reflexivity. Qed.

(* The compare-and-replace caller may skip its final sync only when this
   attempt selected a fresh receipt and the ordinary Pool barrier is covered. *)
Definition serial_replacement_completion (current : bool) (barrier : completion) :=
  if current then barrier else Refuse.

Theorem serial_replacement_reuses_only_current_selector current barrier :
  serial_replacement_completion current barrier = ReuseAnchor <->
    current = true /\ barrier = ReuseAnchor.
Proof. destruct current, barrier; simpl; intuition discriminate. Qed.

Print Assumptions serial_replacement_reuses_only_current_selector.
