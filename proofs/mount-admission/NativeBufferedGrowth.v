(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* The small native writer grows one contiguous, singly owned extent. A
   checked predecessor and one receipt set select the complete successor. *)
Record File := file {
  logical_size : nat;
  payload : list nat;
  accounted : nat
}.

Definition valid (old : File) :=
  length (payload old) = logical_size old /\ accounted old = logical_size old.

Definition extend (limit : nat) (clean : bool) (old : File)
                  (offset : nat) (added : list nat) : option File :=
  if clean && (offset =? logical_size old) && (0 <? length added) &&
     (logical_size old + length added <=? limit) then
    Some (file (logical_size old + length added)
               (payload old ++ added) (accounted old + length added))
  else None.

Theorem extension_preserves_prefix_and_accounts_bytes limit clean old offset added next :
  valid old -> extend limit clean old offset added = Some next ->
  valid next /\ offset = logical_size old /\ payload next = payload old ++ added /\
  logical_size old < logical_size next /\ logical_size next <= limit.
Proof.
  intros [L A]. unfold extend.
  repeat rewrite andb_assoc.
  destruct clean; simpl; [|discriminate].
  destruct (offset =? logical_size old) eqn:O; simpl; [|discriminate].
  destruct (0 <? length added) eqn:P; simpl; [|discriminate].
  destruct (logical_size old + length added <=? limit) eqn:B; [|discriminate].
  intros H. inversion H; subst. simpl.
  apply Nat.eqb_eq in O. apply Nat.ltb_lt in P. apply Nat.leb_le in B.
  unfold valid. simpl. rewrite app_length. repeat split; try reflexivity; lia.
Qed.

Theorem no_hole_publication limit clean old offset added :
  logical_size old < offset -> extend limit clean old offset added = None.
Proof.
  intros H. unfold extend. assert ((offset =? logical_size old) = false) as E
    by (apply Nat.eqb_neq; lia). rewrite E. destruct clean; reflexivity.
Qed.

Definition choose (verified : bool) (same : File -> File -> bool) (old : File)
                  (planned : option File) (received : File) :=
  match verified, planned with
  | true, Some next => if same next received then received else old
  | _, _ => old
  end.

Theorem selected_size_never_separates_from_verified_data same checked old planned received :
  (forall a b, same a b = true -> a = b) ->
  choose checked same old planned received = old \/
  (checked = true /\ planned = Some received /\ choose checked same old planned received = received).
Proof.
  intros exact. unfold choose. destruct checked; [|auto].
  destruct planned as [next|]; [|auto].
  destruct (same next received) eqn:E; [|auto]. apply exact in E. subst. auto.
Qed.

Print Assumptions extension_preserves_prefix_and_accounts_bytes.
Print Assumptions no_hole_publication.
Print Assumptions selected_size_never_separates_from_verified_data.
