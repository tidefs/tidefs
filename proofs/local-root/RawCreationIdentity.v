(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Arith Bool.
Import ListNotations.

(* The adapter compares identities of retained handles, not path names.
   A handle's identity is assumed stable through Store initialization. *)
Fixpoint distinct (members : list nat) : bool :=
  match members with
  | [] => true
  | identity :: later => negb (existsb (Nat.eqb identity) later) && distinct later
  end.

Definition initialize_if_distinct members :=
  if distinct members then members else [].

Theorem admitted_handles_have_distinct_identities members :
  distinct members = true -> NoDup members.
Proof.
  induction members as [|identity later IH]; simpl; intro Pass.
  - constructor.
  - apply andb_true_iff in Pass as [Absent Tail].
    apply negb_true_iff in Absent. constructor; [|now apply IH].
    intro Seen. assert (existsb (Nat.eqb identity) later = true) as Present.
    { apply existsb_exists. exists identity. split; [exact Seen|apply Nat.eqb_refl]. }
    congruence.
Qed.

Theorem duplicate_identities_never_start_initialization members :
  ~ NoDup members -> initialize_if_distinct members = [].
Proof.
  intro Duplicate. unfold initialize_if_distinct.
  destruct (distinct members) eqn:Checked; [|reflexivity].
  exfalso. apply Duplicate. now apply admitted_handles_have_distinct_identities.
Qed.

Example a_repeated_first_handle_leaves_even_the_first_member_untouched :
  initialize_if_distinct [1; 2; 1] = [].
Proof. reflexivity. Qed.

Example distinct_members_keep_their_declared_order :
  initialize_if_distinct [2; 1; 3] = [2; 1; 3].
Proof. reflexivity. Qed.
