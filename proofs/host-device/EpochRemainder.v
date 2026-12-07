(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith Bool Lia.
Local Open Scope N_scope.
(* Inputs are start and checked exclusive end. Empty pieces have no member. *)
Definition clips {V B R O} (lo hi:V->V->V) (lt:V->V->B) (sub:V->V->V)
 (piece:V->V->R) (pair:R->R->O) (choose:B->O->O->O) (none:O) (a e b f:V) :=
 let first:=hi a b in let last:=lo e f in
 choose (lt first last) (pair (piece a (sub first a)) (piece last (sub e last))) none.
Definition split := clips N.min N.max N.ltb N.sub (fun x n:N=>(x,n))
 (fun l r=>Some (l,r)) (fun v yes no=>if v:bool then yes else no) None.
Definition inside (r:N*N) x := fst r<=x<fst r+snd r.
Theorem unchanged_exact a e b f : split a e b f=None <-> ~exists x,a<=x<e /\ b<=x<f.
Proof. unfold split,clips. destruct (N.ltb_spec (N.max a b) (N.min e f));split;try discriminate;try reflexivity;
 [intros Absent;exfalso;apply Absent;exists (N.max a b);lia|intros _ [x [A B]];lia]. Qed.
Theorem remainders_exact a e b f l r : split a e b f=Some(l,r) -> forall x,
 ((inside l x \/ inside r x) <-> a<=x<e /\ ~(b<=x<f)) /\ ~(inside l x /\ inside r x).
Proof. unfold split,clips. destruct (N.ltb_spec (N.max a b) (N.min e f));try discriminate.
 intros E;inversion E;subst;unfold inside;cbn;intros;lia. Qed.
Theorem lengths_partition a e b f l r : split a e b f=Some(l,r) ->
 snd l+(N.min e f-N.max a b)+snd r=e-a.
Proof. unfold split,clips. destruct (N.ltb_spec (N.max a b) (N.min e f));try discriminate.
 intros E;inversion E;subst;cbn;lia. Qed.

(* The adapter smoke writes [1,3) then discards [2,3). Exactly one old
   block remains; a receipt for the zeroed block cannot account for it. *)
Example validation_discard_split : split 1 3 2 3=Some ((1,1),(3,0)).
Proof. reflexivity. Qed.
Example validation_flush_coverage x : (1<=x<3) <-> inside (1,1) x \/ inside (2,1) x.
Proof. unfold inside;cbn;lia. Qed.
