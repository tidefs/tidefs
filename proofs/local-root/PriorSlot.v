(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.Bool NArith.NArith Strings.String.

(* This gate considers one local placement. The prior mark identifies an
   address, not its contents. The later full-placement comparison still
   rejects a retained address with conflicting identities or contents. *)
Definition prior_with {A} (either both:A->A->A) (append carried reuse current:A) :=
 either (either append carried) (both reuse current).
Definition admits previous offset (carried reuse:bool) allocation generation :=
 prior_with orb andb (N.leb previous offset) carried reuse (N.eqb allocation generation).
Theorem admits_exact previous offset carried reuse allocation generation :
 admits previous offset carried reuse allocation generation=true <->
 (previous<=offset)%N \/ carried=true \/ (reuse=true /\ allocation=generation).
Proof. unfold admits,prior_with;rewrite !orb_true_iff,andb_true_iff,N.leb_le,N.eqb_eq;tauto. Qed.
Theorem stale_prefix_refused previous offset reuse allocation generation :
 (offset<previous)%N -> (reuse=false \/ allocation<>generation) ->
 admits previous offset false reuse allocation generation=false.
Proof. intros L N;destruct (admits _ _ _ _ _ _) eqn:E;auto.
 apply admits_exact in E as [B|[F|[R G]]].
 - exact (False_rect _ (N.lt_irrefl offset (N.lt_le_trans _ _ _ L B))).
 - discriminate.
 - intuition congruence.
Qed.
Local Open Scope string_scope.
Definition code := prior_with (fun a b=>a++" || "++b) (fun a b=>"("++a++" && "++b++")")
 "p.offset >= self.previous_frontier" "self.previous.contains(&p.offset)"
 "self.reader.layout.format.supports_reuse()" "p.allocation_generation == self.generation".
Set Printing Width 1000.
Redirect "prior-slot" Eval vm_compute in code.
