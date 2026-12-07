(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith.NArith Strings.String.

(* One descriptor scan supplies both the mirror guard and the graph reader.
   The guard is chosen by the caller (tip or chain); none of these callbacks
   establishes host I/O or graph-decoder correctness. *)
Definition view_with {H S V A:Type} (head:(H->A)->A)
 (scan:H->(S->A)->A) (guard:H->S->A->A) (walk:S->(V->A)->A)
 (frontier:V->A) :=
 head (fun h=>scan h (fun s=>guard h s (walk s frontier))).
Section Check.
Context {H S V:Type} (held:option H) (scan:H->option S) (guard:H->S->bool)
 (first_free:V->N) (next:N).
Inductive decision := NoHead | ScanFailed | Rejected | GraphFailed | InvalidCursor | HeldView (v:V).
Definition view (walk:S->option V) := view_with
 (fun k=>match held with None=>NoHead|Some h=>k h end)
 (fun h k=>match scan h with None=>ScanFailed|Some s=>k s end)
 (fun h s later=>if guard h s then later else Rejected)
 (fun s k=>match walk s with None=>GraphFailed|Some v=>k v end)
 (fun v=>if (first_free v =? next)%N then HeldView v else InvalidCursor).
Theorem view_exact walk v : view walk=HeldView v <->
 exists h s, held=Some h /\ scan h=Some s /\ guard h s=true /\
 walk s=Some v /\ first_free v=next.
Proof.
 unfold view,view_with;split.
 - destruct held as [h|] eqn:Hd;[|discriminate].
   destruct (scan h) as [s|] eqn:Sc;[|discriminate].
   destruct (guard h s) eqn:G;[|discriminate].
   destruct (walk s) as [w|] eqn:W;[|discriminate].
   destruct (_ =? _)%N eqn:E;[|discriminate];apply N.eqb_eq in E.
   intros [= <-];exists h,s;repeat split;assumption || reflexivity.
 - intros (h&s&->&Sc&G&W&E);now rewrite Sc,G,W,E,N.eqb_refl.
Qed.
Theorem guard_before_graph h s : held=Some h -> scan h=Some s ->
 guard h s=false -> forall walk, view walk=Rejected.
Proof. unfold view,view_with;intros -> Sc G walk;now rewrite Sc,G. Qed.
End Check.
Local Open Scope string_scope.
Definition code := "{ " ++ view_with (fun k=>"let (stamp, roots) = self.head.ok_or(Error::NoPublishedRoot)?; "++k "stamp")
 (fun h k=>"let scan = self.member.retained_roots("++h++".generation.get())?; "++k "scan")
 (fun h s later=>"check(&"++s++", RecoveredRoot { "++h++", roots })?; "++later)
 (fun s k=>"let (view, _) = self.member.walk_marked(&"++s++", CatalogUse::Ordinary, retained)?; "++k "view")
 (fun v=>"if "++v++".first_free != self.next { return Err(Error::InvalidAllocation); } Ok("++v++")") ++ " }".
Set Printing Width 2000.
Redirect "held-pool-view" Eval vm_compute in code.
