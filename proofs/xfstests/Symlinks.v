(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool Lia.
Import ListNotations.

(* One directory. Depth 0 names the regular file; depth 1 is symlink_00.
   A terminal lookup costs no link traversal, even with no budget left. *)
Inductive name := Depth (n : nat) | Self | Absent.
Inductive node := File (id : nat) | Link (target : name) | Missing.
Inductive result := Hit (id : nat) | Eloop | Noent | Other.
Definition layout width id p := match p with
  | Depth 0 => File id | Depth (S n) => if n <? width then Link (Depth n) else Missing
  | Self => Link Self | Absent => Missing end.
Fixpoint follow fuel (lookup : name -> node) p := match lookup p with
  | File id => Hit id | Missing => Noent | Link q =>
    match fuel with 0 => Eloop | S k => follow k lookup q end end.
Theorem chain_exact w id n k : n <= w -> follow k (layout w id) (Depth n) =
  if n <=? k then Hit id else Eloop.
Proof.
  revert n. induction k as [|k IH]; intros [|n] H; cbn [follow layout]; try reflexivity;
    rewrite (proj2 (Nat.ltb_lt n w) ltac:(lia)); [reflexivity|apply IH; lia].
Qed.
Theorem self_exhausts w id k : follow k (layout w id) Self = Eloop.
Proof. induction k; cbn; auto. Qed.
Theorem missing_is_not_loop k lookup p : lookup p = Missing -> follow k lookup p = Noent.
Proof. destruct k; cbn; now intros ->. Qed.

Definition query w := map Depth (seq 1 w) ++ [Self].
Definition observation w id k := map (follow k (layout w id)) (query w).
Definition result_eq : forall a b : result, {a=b}+{a<>b}.
Proof. decide equality; apply Nat.eq_dec. Defined.
Definition agrees a b := if list_eq_dec result_eq a b then true else false.
(* Do not learn a different limit per pathname. There must be a shallow
   success and a deep refusal, as well as a refusal for the cyclic link. *)
Definition accepts w id seen := existsb (fun k => agrees seen (observation w id k)) (seq 1 (w-1)).
Theorem accepts_exact w id seen : accepts w id seen = true <->
  exists k, 0 < k /\ k < w /\ seen = observation w id k.
Proof.
  unfold accepts, agrees. rewrite existsb_exists. split.
  - intros [k [R E]]. apply in_seq in R. destruct list_eq_dec; [exists k; intuition lia|discriminate].
  - intros [k [Lo [Hi ->]]]. exists k. split; [apply in_seq; lia|]. destruct list_eq_dec; congruence.
Qed.
Theorem row_shape w id k : observation w id k =
  map (fun n => if n <=? k then Hit id else Eloop) (seq 1 w) ++ [Eloop].
Proof.
  unfold observation, query. rewrite map_app, map_map. cbn [map]. rewrite self_exhausts.
  f_equal. apply map_ext_in. intros n N. apply in_seq in N. apply chain_exact; lia.
Qed.

(* The adapter passes the target to storage as bytes. The target stays
   unchanged if it passes the existing nonempty and no-NUL checks. *)
Definition store_target (target : list nat) :=
  match target with
  | [] => None
  | _ => if existsb (Nat.eqb 0) target then None else Some target
  end.

Theorem readlink_preserves_target_bytes target :
  target <> [] -> existsb (Nat.eqb 0) target = false ->
  store_target target = Some target.
Proof.
  destruct target as [|byte rest].
  - intros nonempty. contradiction.
  - intros _ no_nul. unfold store_target. now rewrite no_nul.
Qed.

(* Linux symlink permission bits do not depend on the caller's umask. *)
Definition linux_symlink_mode (_umask : nat) := 511.

Theorem linux_symlink_mode_is_0777 umask : linux_symlink_mode umask = 511.
Proof. reflexivity. Qed.
