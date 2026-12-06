(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.Bool.
Require HeldRoot.
(* Bind the same verified catalog to both admission and staging. A caller of
   takeover already has the result of admission against the final graph. *)
Definition bind_with {A B C} (bind:A->(B->C)->C) source next := bind source next.
Definition then_some {A B:Type} (x:option A) (f:A->option B) := match x with Some a=>f a | None=>None end.
Section Creation.
Context {Catalog:Type} (accept:Catalog->bool).
Definition admitted (c:Catalog) := if accept c then Some c else None.
Definition live cursor scan := bind_with then_some (HeldRoot.at_cursor cursor scan) admitted.
Theorem live_exact cursor scan c : live cursor scan=Some c <-> scan=Some(c,cursor) /\ accept c=true.
Proof. unfold live,bind_with,then_some,admitted;destruct (HeldRoot.at_cursor cursor scan) as [v|] eqn:E;try destruct (accept v) eqn:A;split;try discriminate.
 - intros [= <-];now apply HeldRoot.cursor_exact in E.
 - intros (H&_);apply HeldRoot.cursor_exact in H;congruence.
 - intros (H&T);apply HeldRoot.cursor_exact in H;congruence.
 - intros (H&_);apply HeldRoot.cursor_exact in H;congruence. Qed.
(* None means no stage invocation, not merely a failed publication. *)
Definition stage_input {Plan} (budget:Catalog->option Plan) (source:option Catalog) :=
 bind_with then_some source (fun c=>option_map (fun p=>(c,p)) (budget c)).
Theorem stage_exact {Plan} (budget:Catalog->option Plan) source c p : stage_input budget source=Some(c,p) <-> source=Some c /\ budget c=Some p.
Proof. unfold stage_input,bind_with,then_some;destruct source as [v|];try destruct (budget v) eqn:B;cbn;intuition congruence. Qed.
Theorem reusable {Plan} (budget:Catalog->option Plan) scan cursor c : scan=Some(c,cursor) -> accept c=true -> stage_input budget (live cursor scan)=stage_input budget (Some c).
Proof. intros S A;now rewrite (proj2 (live_exact _ _ _) (conj S A)). Qed.
End Creation.
