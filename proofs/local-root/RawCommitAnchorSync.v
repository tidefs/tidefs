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
