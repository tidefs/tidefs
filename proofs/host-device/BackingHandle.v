(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List NArith.
Import ListNotations.
(* Table entries name open file descriptions, not inodes or paths.  Duplicating
   a live handle installs the same description in a fresh, private slot. *)
Definition table := N -> option N.
Definition set (t:table) (slot:N) (value:option N) : table :=
 fun i => if N.eqb i slot then value else t i.
Definition capture (t:table) source private := match t source, t private with
 | Some file,None => Some (set t private (Some file)) | _,_ => None end.
Definition edit := (N * option N)%type.
Definition apply_edit (t:table) (e:edit) := set t (fst e) (snd e).
Lemma own_slot t slot v : set t slot v slot = v.
Proof. unfold set. now rewrite N.eqb_refl. Qed.
Lemma other_slot t slot v i : i <> slot -> set t slot v i = t i.
Proof. intro H. unfold set. apply N.eqb_neq in H. now rewrite H. Qed.
Theorem capture_live t src private held : capture t src private = Some held ->
 exists file, t src=Some file /\ t private=None /\ src<>private /\ held private=Some file.
Proof. unfold capture. destruct (t src) as [f|] eqn:E, (t private) eqn:P; try discriminate.
 intros [= <-]. exists f. repeat split; try congruence. apply own_slot. Qed.
Lemma private_unchanged es t private : Forall (fun e:edit => private<>fst e) es ->
 fold_left apply_edit es t private = t private.
Proof. revert t. induction es as [|[slot val] tl IH]; cbn; intros t H; auto.
 inversion H; subst. rewrite IH by assumption. apply other_slot; assumption. Qed.
Theorem retained es t src private held : capture t src private = Some held ->
 Forall (fun e:edit => private<>fst e) es -> fold_left apply_edit es held private = t src.
Proof. intros C E. rewrite private_unchanged by exact E. apply capture_live in C.
 destruct C as [file [S [_ [_ P]]]]. congruence. Qed.
Theorem release_only_private held private i :
 set held private None private=None /\ (i<>private -> set held private None i=held i).
Proof. split; [apply own_slot|apply other_slot]. Qed.
