(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith List Lia.
Require Import NodeWorkerSlots.
Import ListNotations.

(* One governor keeps its kernel slot until its last cache reference dies.
   A denied governor has a zero envelope. Pool and dataset admission are
   independent: their retained weights fit entirely within this envelope. *)
Definition resident := (nat * nat)%type.
Definition total (owners : list resident) :=
  fold_right (fun row n => snd row + n) 0 owners.

Theorem owners_cannot_exceed_reservation cap unit owners :
  bounded cap (map fst owners) ->
  Forall (fun row => snd row <= unit) owners ->
  total owners <= cap * unit.
Proof.
  intros Slots Each.
  pose proof (locks_bound_admission cap (map fst owners) Slots) as Count.
  rewrite length_map in Count.
  assert (Weight : total owners <= length owners * unit).
  { clear Slots Count. induction Each; simpl in *; lia. }
  eapply Nat.le_trans; [exact Weight|]. apply Nat.mul_le_mono_r. exact Count.
Qed.

Theorem owner_exit_releases_exact_slot cap unit before after id weight :
  bounded cap (map fst (before ++ (id, weight) :: after)) ->
  Forall (fun row => snd row <= unit) (before ++ (id, weight) :: after) ->
  ~ In id (map fst (before ++ after)) /\
  total (before ++ (id, weight) :: after) = total (before ++ after) + weight.
Proof.
  intros [Unique _] Each. clear Each.
  split.
  - rewrite map_app in *. simpl in Unique.
    induction before as [|[slot n] rest IH]; simpl in *.
    + inversion Unique; assumption.
    + inversion Unique as [| a rest' Fresh Tail]; subst.
      intros [Same | Inside].
      * apply Fresh. apply in_or_app. right. now left.
      * now apply (IH Tail).
  - clear Unique. induction before as [|[slot n] rest IH]; simpl; [lia|].
    rewrite IH. lia.
Qed.
