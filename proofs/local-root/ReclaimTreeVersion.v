(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* The tree exposes one ordered sequence; an immutable fork at a held
   root cannot change a different range. Balanced siblings redistribute
   the same sequence. Structural checksums are not value identities. *)
Section Queue.
Variable A : Type.
Definition join (before left right after : list A) := before ++ left ++ right ++ after.
Theorem redistribute before left right after n :
  join before (firstn n (left ++ right)) (skipn n (left ++ right)) after =
  join before left right after.
Proof. unfold join. rewrite (app_assoc (firstn n (left ++ right)) (skipn n (left ++ right)) after), firstn_skipn. now rewrite (app_assoc left right after). Qed.
Theorem merge before left right after :
  join before (left ++ right) [] after = join before left right after.
Proof. unfold join. simpl. now rewrite (app_assoc left right after). Qed.
Theorem split_size count limit :
  limit >= 2 -> count > limit -> count <= 2 * limit ->
  (limit + 1) / 2 <= count / 2 /\ count / 2 <= limit /\
  (limit + 1) / 2 <= count - count / 2 /\ count - count / 2 <= limit.
Proof.
  intros Hlimit Hlo Hhi.
  pose proof (Nat.div_mod count 2 ltac:(discriminate)) as Hcount.
  pose proof (Nat.mod_upper_bound count 2 ltac:(discriminate)) as Rcount.
  pose proof (Nat.div_mod (limit + 1) 2 ltac:(discriminate)) as Hmin.
  pose proof (Nat.mod_upper_bound (limit + 1) 2 ltac:(discriminate)) as Rmin.
  lia.
Qed.
Variable contents : nat -> list A.
Definition install (live held candidate : nat) :=
  if Nat.eqb live held then Some (contents candidate) else None.
Theorem exact_join live held candidate image :
  install live held candidate = Some image ->
  contents live = contents held /\ image = contents candidate.
Proof.
  unfold install; destruct (Nat.eqb_spec live held); [|discriminate].
  subst. intros H. inversion H. auto.
Qed.
End Queue.
Print Assumptions redistribute.
Print Assumptions merge.
Print Assumptions split_size.
Print Assumptions exact_join.

Module Checkpoint.
(* A limit can change the route, but not the selected set or which state
   is allowed to undo. Late verification failure is not a clean decline. *)
Inductive stage := Open | Refused | Installed | LateFailure.
Definition undo (s : stage) := match s with Open | Refused => true | _ => false end.
Definition candidate (selected dropped : list nat) := selected ++ dropped.
Definition queue (s : stage) (selected dropped : list nat) :=
  if undo s then selected else candidate selected dropped.
Theorem complete s base dropped id : undo s = false -> In id dropped -> In id (queue s base dropped).
Proof. unfold queue, candidate. intros H E. rewrite H. apply in_or_app. now right. Qed.
Theorem no_late_undo base dropped : queue LateFailure base dropped = queue Installed base dropped.
Proof. reflexivity. Qed.
Theorem refusal base dropped : queue Refused base dropped = base.
Proof. reflexivity. Qed.
Print Assumptions complete.
Print Assumptions no_late_undo.
Print Assumptions refusal.
End Checkpoint.

Module PrefixImage.
Section Project.
Variable A : Type.
Variables prior live : nat -> list A.
Variable changed : nat -> bool.
Variable same_image : bool.
Hypothesis covers : same_image = true -> forall p, changed p = false -> prior p = live p.
Definition image p := if same_image then (if changed p then live p else prior p) else live p.
Theorem ordered rows : map image rows = map live rows.
Proof.
  apply map_ext. intro p. unfold image.
  destruct same_image eqn:S; [|reflexivity]. destruct (changed p) eqn:C; [reflexivity|].
  apply covers; auto.
Qed.
End Project.
Print Assumptions ordered.
End PrefixImage.
