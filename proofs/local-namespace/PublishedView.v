(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.Bool.
Require HeldRoot.
(* Graph walks may fail even when the descriptor operation succeeded. The
   walk in Rust is guarded by held_after for this specific predecessor/tip. *)
Section Publication.
Context {Record Head View:Type} (head:Record->Head) (same:Head->Head->bool)
 (exact:forall x y,same x y=true <-> x=y) (generation:Head->nat).
Variables (pair:option(Record*Record)) (prior written:Head) (cursor:nat)
 (graph:Head->option(View*nat)).
Definition published := if Nat.eqb (generation written) (S(generation prior)) then
 match HeldRoot.after head same pair prior with Some tip=>if same tip written then HeldRoot.at_cursor cursor (graph tip) else None |None=>None end else None.
Theorem published_exact v : published=Some v <-> generation written=S(generation prior) /\
 (exists p t,pair=Some(p,t) /\ head p=prior /\ head t=written) /\ graph written=Some(v,cursor).
Proof. unfold published;split.
 - destruct (Nat.eqb_spec (generation written) (S(generation prior)));[|discriminate].
   destruct (HeldRoot.after head same pair prior) as [tip|] eqn:A;[|discriminate].
   destruct (same tip written) eqn:T;[|discriminate]. apply exact in T;subst tip.
   intro G;apply HeldRoot.cursor_exact in G;apply (HeldRoot.after_exact head same exact) in A;tauto.
 - intros (G&A&V);rewrite G,Nat.eqb_refl,(proj2 (HeldRoot.after_exact head same exact _ _ _) A), (proj2 (exact written written) eq_refl).
   now apply HeldRoot.cursor_exact. Qed.
End Publication.
Definition accept_with {T B R:Type} (choose:B->R->R->R) (eq:T->T->B) expected observed yes no := choose (eq observed expected) yes no.
Section Receipt.
Context {Stamp Catalog:Type} (same:Catalog->Catalog->bool) (exact:forall a b,same a b=true <-> a=b) (wanted:Catalog) (view:Stamp->option Catalog).
Definition receipt (published:option Stamp) := match published with Some s=>match view s with
 |Some c=>accept_with (fun (b:bool) y n=>if b then y else n) same wanted c (Some s) None |None=>None end|None=>None end.
Theorem receipt_exact label s : receipt label=Some s <-> label=Some s /\ view s=Some wanted.
Proof. unfold receipt,accept_with. destruct label as [t|];[|split;[discriminate|intros [H _];discriminate]].
 destruct (view t) as [c|] eqn:V.
 - destruct (same c wanted) eqn:C.
   + apply exact in C;subst c;split;[intros [= <-];auto|intros [E _];exact E].
   + split;[discriminate|intros [[= <-] H];rewrite V in H;injection H as ->;rewrite (proj2 (exact _ _) eq_refl) in C;discriminate].
 - split;[discriminate|intros [[= <-] H];congruence].
Qed.
End Receipt.
