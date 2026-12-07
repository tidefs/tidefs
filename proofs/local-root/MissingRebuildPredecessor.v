(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* The carrier checks GUID/epoch/roster identity against a validated local
   lifecycle record while holding the exclusive recovery-only Pool owner. *)
Record DetachedEvidence := {
  recovery_only : bool;
  active_rebuild : bool;
  predecessor_declared_missing : bool;
  exact_pool_fence_and_roster : bool
}.

Definition known_missing (e : DetachedEvidence) : bool :=
  recovery_only e && active_rebuild e && predecessor_declared_missing e
    && exact_pool_fence_and_roster e.

Inductive Fallback := Attached | Absent | Refused.

Definition predecessor_fallback (attached : bool) (e : DetachedEvidence) :=
  if attached then Attached else if known_missing e then Absent else Refused.

Theorem no_fallback_only_for_exact_missing_predecessor : forall attached e,
  predecessor_fallback attached e = Absent <->
    attached = false /\ recovery_only e = true /\ active_rebuild e = true /\
    predecessor_declared_missing e = true /\ exact_pool_fence_and_roster e = true.
Proof.
  intros attached [owner active missing exact_id].
  destruct attached, owner, active, missing, exact_id; cbn; intuition discriminate.
Qed.

Theorem unexpected_detach_is_refused : forall e,
  known_missing e = false -> predecessor_fallback false e = Refused.
Proof. intros e H. unfold predecessor_fallback. now rewrite H. Qed.

Theorem attached_predecessor_keeps_existing_read_path : forall e,
  predecessor_fallback true e = Attached.
Proof. reflexivity. Qed.

Print Assumptions no_fallback_only_for_exact_missing_predecessor.
Print Assumptions unexpected_detach_is_refused.
Print Assumptions attached_predecessor_keeps_existing_read_path.
