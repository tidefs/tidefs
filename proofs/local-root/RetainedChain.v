(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.Bool Lists.List Arith.PeanoNat NArith.NArith Strings.String.
Import ListNotations.

(* Input is the sorted list of decoded candidates from both pairs, without
   omissions. Slot decoding, pair collection, sorting and graph I/O are separate.
   Each link is the whole continuity test from RootLink. *)
Definition select_with {Tip A:Type} (tip:(Tip->A)->A)
 (shape:Tip->A->A) (links:A->A) (floor:Tip->A->A) (accept:Tip->A) :=
 tip (fun r=>shape r (links (floor r (accept r)))).
Section Chain.
Context {Record:Type} (generation:Record->N) (link:Record->Record->bool).
Inductive decision := Unpublished | Ambiguous | Broken (a b:Record) | BelowFloor | Selected (r:Record).
Definition valid_shape (xs:list Record) r :=
 (List.length xs <=? 3)%nat && (negb (List.length xs =? 1)%nat || (generation r =? 1)%N).
Definition no_link_failure xs := find (fun '(a,b)=>negb (link a b)) (combine xs (tl xs)).
Definition select xs minimum := select_with
 (fun k=>match hd_error (rev xs) with None=>Unpublished | Some r=>k r end)
 (fun r next=>if valid_shape xs r then next else Ambiguous)
 (fun next=>match no_link_failure xs with None=>next | Some (a,b)=>Broken a b end)
 (fun r next=>if (minimum <=? generation r)%N then next else BelowFloor) Selected.

Lemma valid_shape_exact xs r : valid_shape xs r=true <->
 (List.length xs<=3)%nat /\ (List.length xs=1%nat -> generation r=1%N).
Proof. unfold valid_shape;rewrite andb_true_iff,Nat.leb_le,orb_true_iff,negb_true_iff,Nat.eqb_neq,N.eqb_eq;destruct (Nat.eq_dec (List.length xs) 1) as [E|E];intuition congruence. Qed.
Lemma link_failure_exact xs : no_link_failure xs=None <->
 forall a b, In (a,b) (combine xs (tl xs)) -> link a b=true.
Proof. unfold no_link_failure;split.
 - intros F a b I;apply (find_none _ _ F (a,b)) in I;now apply negb_false_iff in I.
 - intro H;destruct (find _ _) as [[a b]|] eqn:F;auto.
   apply find_some in F as [I E];rewrite (H a b I) in E;discriminate.
Qed.
Theorem selected_exact xs minimum r : select xs minimum=Selected r <->
 hd_error (rev xs)=Some r /\ (List.length xs<=3)%nat /\
 (List.length xs=1%nat -> generation r=1%N) /\
 (forall a b, In (a,b) (combine xs (tl xs)) -> link a b=true) /\
 (minimum<=generation r)%N.
Proof.
 unfold select,select_with. destruct (hd_error (rev xs)) as [s|];[|intuition discriminate].
 split.
 - destruct (valid_shape xs s) eqn:S;[|discriminate]. apply valid_shape_exact in S as [W F].
   destruct (no_link_failure xs) as [[a b]|] eqn:L;[discriminate|]. pose proof (proj1 (link_failure_exact xs) L) as All.
   destruct (_ <=? _)%N eqn:M;[|discriminate]. apply N.leb_le in M. intros [= <-];auto.
 - intros ([= <-]&W&F&L&M). rewrite (proj2 (valid_shape_exact _ _) (conj W F)),
   (proj2 (link_failure_exact _) L), (proj2 (N.leb_le _ _) M);reflexivity.
Qed.
Theorem broken_before_floor xs r a b : hd_error (rev xs)=Some r -> valid_shape xs r=true ->
 no_link_failure xs=Some(a,b) -> forall minimum, select xs minimum=Broken a b.
Proof. unfold select,select_with;intros T S L minimum;now rewrite T,S,L. Qed.
Theorem below_floor_exact xs minimum : select xs minimum=BelowFloor <->
 exists r,hd_error (rev xs)=Some r /\ valid_shape xs r=true /\ no_link_failure xs=None /\ (generation r<minimum)%N.
Proof.
 unfold select,select_with;destruct (hd_error (rev xs)) as [r|].
 2:{ split;[discriminate|intros [r [E _]];discriminate E]. }
 split.
 - destruct (valid_shape xs r) eqn:S;[|discriminate].
   destruct (no_link_failure xs) as [[a b]|] eqn:L;[discriminate|].
   destruct (_ <=? _)%N eqn:M;[discriminate|]. intros _;apply N.leb_gt in M;eauto.
 - intros (s&[= <-]&S&L&M);now rewrite S,L,(proj2 (N.leb_gt _ _) M).
Qed.
End Chain.
Local Open Scope string_scope.
Definition code := "{ " ++ select_with
 (fun k=>"let tip = records.last().ok_or(ChainError::Unpublished)?; "++k "tip")
 (fun t next=>"if records.len() > 3 || (records.len() == 1 && generation("++t++").get() != 1) { return Err(ChainError::Ambiguous); } "++next)
 (fun next=>"for pair in records.windows(2) { if !linked(&pair[0], &pair[1]) { return Err(ChainError::Broken(generation(&pair[0]), generation(&pair[1]))); } } "++next)
 (fun t next=>"if generation("++t++").get() < minimum { return Err(ChainError::BelowFloor); } "++next)
 (fun t=>"Ok("++t++")") ++ " }".
Set Printing Width 2000.
Redirect "retained-chain" Eval vm_compute in code.
