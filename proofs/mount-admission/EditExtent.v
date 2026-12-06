(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith.NArith Lia.
Local Open Scope N_scope.
(* After writer, identity, live-link and handle checks. Lengths are byte
   counts; a caller must not seek a successor generation before this decision. *)
Inductive request := Resize (bytes:N) | Write (offset count:N).
Inductive decision := Keep | TooLarge | Stage (length:N).
Definition resize (over equal:bool) (bytes:N) :=
 if over then TooLarge else if equal then Keep else Stage bytes.
Definition write (empty outside exceeds:bool) (size:N) :=
 if empty then Keep else if outside then TooLarge else if exceeds then TooLarge else Stage size.
Definition plan limit old r := match r with
| Resize n=>resize (limit <? n) (n =? old) n
| Write o n=>write (n =? 0) (limit <? o) (limit-o <? n) (N.max old (o+n)) end.
Theorem resize_keep limit old n: old<=limit -> (plan limit old (Resize n)=Keep <-> n=old).
Proof. intro H. simpl. unfold resize. destruct (N.ltb_spec limit n), (N.eqb_spec n old); intuition (lia || congruence). Qed.
Theorem resize_submit limit old n l: plan limit old (Resize n)=Stage l <-> n<=limit /\ n<>old /\ l=n.
Proof. simpl. unfold resize. destruct (N.ltb_spec limit n), (N.eqb_spec n old); intuition (congruence || lia). Qed.
Theorem write_empty limit old o : plan limit old (Write o 0)=Keep.
Proof. reflexivity. Qed.
Theorem write_submit limit old o n l: plan limit old (Write o n)=Stage l <->
 0<n /\ o+n<=limit /\ l=N.max old (o+n).
Proof. simpl. unfold write. destruct (N.eqb_spec n 0), (N.ltb_spec limit o), (N.ltb_spec (limit-o) n); intuition (congruence || lia). Qed.
Theorem write_reject limit old o n: plan limit old (Write o n)=TooLarge <-> 0<n /\ limit<o+n.
Proof. simpl. unfold write. destruct (N.eqb_spec n 0), (N.ltb_spec limit o), (N.ltb_spec (limit-o) n); intuition (congruence || lia). Qed.
Theorem staged_bounded limit old r l: old<=limit -> plan limit old r=Stage l -> l<=limit.
Proof. intros H S. destruct r. apply resize_submit in S; lia. apply write_submit in S; lia. Qed.

(* The tree below is also the Rust printer's input. Arithmetic is evaluated
   only at reached nodes; in particular, never form a wrapped exclusive end. *)
Inductive amount := Bound | Old | At | Count | Requested | Zero
 | Sub (x y:amount) | Add (x y:amount) | Max (x y:amount).
Inductive code := RetKeep | RetLarge | RetStage (size:amount)
 | IfOver (x y:amount) (yes no:code) | IfEqual (x y:amount) (yes no:code).
Definition resize_code := IfOver Requested Bound RetLarge
 (IfEqual Requested Old RetKeep (RetStage Requested)).
Definition write_code := IfEqual Count Zero RetKeep
 (IfOver At Bound RetLarge (IfOver Count (Sub Bound At) RetLarge
   (RetStage (Max Old (Add At Count))))).
Fixpoint value lim old at_ count requested x := match x with
| Bound=>lim | Old=>old | At=>at_ | Count=>count | Requested=>requested | Zero=>0
| Sub a b=>value lim old at_ count requested a - value lim old at_ count requested b
| Add a b=>value lim old at_ count requested a + value lim old at_ count requested b
| Max a b=>N.max (value lim old at_ count requested a) (value lim old at_ count requested b) end.
Fixpoint run (v:amount->N) c := match c with RetKeep=>Keep | RetLarge=>TooLarge
| RetStage n=>Stage (v n) | IfOver x y t f=>if v y <? v x then run v t else run v f
| IfEqual x y t f=>if v x =? v y then run v t else run v f end.
Theorem compiled_exact lim old r : plan lim old r = match r with
| Resize n=>run (value lim old 0 0 n) resize_code
| Write o n=>run (value lim old o n 0) write_code end.
Proof. destruct r; reflexivity. Qed.
