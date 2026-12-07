(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.Bool NArith.NArith Lists.List Strings.String Numbers.DecimalString.
Require HeldMirrors.
Import ListNotations.
(* One locked owner's post-publication scan. Decoding the two slots, electing
   the tip and walking its graph are inputs, not proofs about host I/O. *)
Definition shape {A} (both:A->A->A) (first empty snapshots frontier:A) :=
 both first (both empty (both snapshots frontier)).
Definition vacant {A} (xs:list A) := match xs with []=>true | _=>false end.
Lemma vacant_exact {A} (xs:list A) : vacant xs=true <-> xs=[].
Proof. destruct xs;cbn;intuition congruence. Qed.
Definition initial_frames := 3%N.
Section Scan.
Context {Root Record Row Snap:Type} (root:Record->Root)
 (eqr:forall a b:Root,{a=b}+{a<>b}) (eqd:forall a b:Record,{a=b}+{a<>b})
 (p b:Root->option Record) (generation:Root->N) (base block cursor:N)
 (graph:Root->option (list Row * list Snap * N)).
Definition formatted_end := (base+initial_frames*block)%N.
Definition receipt held tip :=
 if HeldMirrors.tip_ok root eqr eqd p b held tip then
 match graph tip with Some (rows,snaps,n) =>
 if N.eqb n cursor && shape andb (N.eqb (generation tip) 1) (vacant rows)
    (vacant snaps) (N.eqb n formatted_end) then Some tip else None
 | None=>None end else None.
Theorem receipt_exact held tip r : receipt held tip=Some r <->
 r=tip /\ tip=held /\ HeldMirrors.copies root p b tip /\ generation tip=1%N /\
 graph tip=Some ([],[],formatted_end) /\ cursor=formatted_end.
Proof.
 unfold receipt;destruct (HeldMirrors.tip_ok root eqr eqd p b held tip) eqn:T.
 - apply HeldMirrors.tip_exact in T as [H C].
   destruct (graph tip) as [[[rows snaps] n]|] eqn:G;[|intuition discriminate].
   unfold shape;destruct (_ && _) eqn:S.
   + rewrite !andb_true_iff,!N.eqb_eq,!vacant_exact in S.
     destruct S as [N [F [R [L E]]]];subst;intuition congruence.
   + split;[discriminate|intros (_&_&_&F&E&N)];inversion E;subst.
     rewrite F,!N.eqb_refl in S;discriminate.
 - split;[discriminate|intros (_&H&C&_)];exfalso.
   pose proof (proj2 (HeldMirrors.tip_exact root eqr eqd p b held tip) (conj H C));congruence.
Qed.
Theorem missing_copy held tip : p tip=None \/ b tip=None -> receipt held tip=None.
Proof. intros L;destruct (receipt held tip) eqn:E;auto.
 apply receipt_exact in E as (_&_&(d&P&B&_)&_);intuition congruence. Qed.
End Scan.
Local Open Scope string_scope.
Definition code := "{ const { assert!(GENESIS_FRAMES == " ++ NilZero.string_of_uint (N.to_uint initial_frames) ++ "); } " ++ shape (fun a b=>a++" && "++b) "view.stamp().generation == NonZeroU64::MIN"
 "view.catalog.is_empty()" "view.snapshots.is_empty()" "view.first_free == LABEL_AREA_BYTES + GENESIS_FRAMES * BLOCK" ++ " }".
Set Printing Width 1000.
Redirect "genesis-stamp" Eval vm_compute in code.
