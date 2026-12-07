(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.

(* One exclusive filesystem owner. Pending slots belong to its accepted
   dirty group; other slots do not. This models whether to drain that group
   before a namespace mutation, not the contents of the group, media, or
   the namespace operation's own commit and rollback. *)
Inductive decision := Admit | Refuse | Drain.

Definition plan (explicit : bool) (pending other cap : nat) : decision :=
  if pending + other <? cap then Admit
  else if explicit || (pending =? 0) then Refuse else Drain.

(* A successful drain releases only pending slots. Its failure stops before
   attempting to obtain the namespace slot. Admission is never a loop. *)
Definition acquire (explicit drain_ok : bool) (pending other cap : nat) : bool :=
  match plan explicit pending other cap with
  | Admit => true
  | Refuse => false
  | Drain => drain_ok && (other <? cap)
  end.

Theorem explicit_group_is_not_split pending other cap :
  plan true pending other cap <> Drain.
Proof. unfold plan. destruct (pending + other <? cap); discriminate. Qed.

Theorem no_progress_attempt_without_owned_debt explicit other cap :
  plan explicit 0 other cap <> Drain.
Proof. unfold plan. destruct (0 + other <? cap); destruct explicit; discriminate. Qed.

Theorem failed_drain_never_admits explicit pending other cap :
  plan explicit pending other cap = Drain -> acquire explicit false pending other cap = false.
Proof. unfold acquire. now intros ->. Qed.

Theorem drained_slots_allow_retry pending other cap :
  0 < pending -> other < cap -> cap <= pending + other ->
  acquire false true pending other cap = true.
Proof.
  intros Hpending Hother Hcap. unfold acquire, plan.
  apply Nat.ltb_ge in Hcap. apply Nat.ltb_lt in Hother.
  destruct pending; [lia|]. now rewrite Hcap, Hother.
Qed.

Theorem admitted_slot_stays_under_cap explicit drain_ok pending other cap :
  acquire explicit drain_ok pending other cap = true ->
  match plan explicit pending other cap with
  | Admit => S (pending + other) <= cap
  | Drain => S other <= cap
  | Refuse => False
  end.
Proof.
  unfold acquire, plan. destruct (pending + other <? cap) eqn:E.
  - apply Nat.ltb_lt in E. lia.
  - destruct (explicit || (pending =? 0)); [discriminate|].
    intro H. apply andb_true_iff in H as [_ H]. apply Nat.ltb_lt in H. lia.
Qed.
