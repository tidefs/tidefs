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
