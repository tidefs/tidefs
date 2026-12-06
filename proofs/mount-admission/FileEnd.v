(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.Bool Arith.PeanoNat.
(* A FLUSH can be repeated on the same description; RELEASE is final.
   The boolean on RELEASE is the dispatched FUSE_RELEASE_FLUSH bit. *)
Inductive operation := Flush | Release (flush:bool).
Inductive step := Barrier | Retire.
Definition steps op := match op with
| Flush=>Barrier::nil | Release false=>Retire::nil | Release true=>Barrier::Retire::nil end%list.
Inductive answer (E:Type) := BadHandle | Done | Failed (why:E).
Arguments BadHandle {E}. Arguments Done {E}. Arguments Failed {E} _.
Record outcome (E:Type) := { live:bool; checked:bool; reply:answer E }.
Arguments Build_outcome {E}.
(* A barrier error is latched for the reply, not an early return that could
   skip retirement. An invalid request has no effect on a mismatched slot. *)
Fixpoint execute {E} (xs:list step) (fault:option E) (s:outcome E) := match xs with
| nil=>s | cons Barrier tail=>execute tail fault (Build_outcome (live _ s) true
     (match fault with None=>Done | Some e=>Failed e end))
| cons Retire tail=>execute tail fault (Build_outcome false (checked _ s) (reply _ s)) end.
Definition perform {E} valid occupied op (fault:option E) := if valid:bool then
 execute (steps op) fault (Build_outcome true false Done)
 else Build_outcome occupied false BadHandle.
Theorem wrong_slot_stutters {E} occupied op (fault:option E):
 perform false occupied op fault=Build_outcome occupied false BadHandle.
Proof. reflexivity. Qed.
Theorem flush_keeps_handle {E} (fault:option E): perform true true Flush fault=
 Build_outcome true true (match fault with None=>Done | Some e=>Failed e end).
Proof. reflexivity. Qed.
Theorem final_release {E} flag (fault:option E): perform true true (Release flag) fault=
 Build_outcome false flag (if flag then match fault with None=>Done | Some e=>Failed e end else Done).
Proof. destruct flag; reflexivity. Qed.
Theorem failure_not_a_retry {E} (e:E) follow: let s:=perform true true (Release true) (Some e) in
 reply _ s=Failed e /\ perform (live _ s) (live _ s) follow (Some e)=Build_outcome false false BadHandle.
Proof. split; reflexivity. Qed.

(* The adapter projects only file slots to (inode, mode); directory or
   absent handles have no such owner. Pathnames never participate. *)
Definition accepts_slot {I B} (both:B->B->B) (different equal:I->I->B) zero root node owner :=
 both (both (different node zero) (different node root)) (equal owner node).
Definition select {M} root node (slot:option (nat*M)) := match slot with
| Some (owner,mode) => if accepts_slot andb (fun a b=>negb (Nat.eqb a b)) Nat.eqb 0 root node owner
                       then Some (owner,mode) else None
| None=>None end.
Theorem selects_file {M} root node (slot:option (nat*M)) owner mode :
 select root node slot=Some(owner,mode) <->
 slot=Some(owner,mode) /\ owner=node /\ node<>0 /\ node<>root.
Proof. unfold select,accepts_slot. destruct slot as [[n m]|];[|intuition discriminate].
 destruct (Nat.eqb_spec node 0), (Nat.eqb_spec node root), (Nat.eqb_spec n node);
 cbn; intuition congruence. Qed.

(* Read one handle's file projection to validate it. Retire only that key;
   a directory can occupy a slot without having a file projection. *)
Section Table.
Context {Slot M E:Type} (file:Slot->option (nat*M)) (slots:nat->option Slot).
Variables root node fh:nat.
Definition target := select root node (match slots fh with Some s=>file s | None=>None end).
Definition after_table op (fault:option E) key := match target with
| None=>slots key
| Some _=> if Nat.eqb key fh && negb (live _ (perform true true op fault)) then None else slots key
end.
Theorem other_slots_unchanged op fault key : key<>fh -> after_table op fault key=slots key.
Proof. intro N;unfold after_table;destruct target;auto;apply Nat.eqb_neq in N;now rewrite N. Qed.
Theorem invalid_keeps_table op fault : target=None -> forall key,after_table op fault key=slots key.
Proof. unfold after_table;intros ->;auto. Qed.
Theorem selected_slot_exact owner mode op fault : target=Some (owner,mode) ->
 after_table op fault fh=match op with Flush=>slots fh | Release _=>None end.
Proof. unfold after_table;intros ->;rewrite Nat.eqb_refl;destruct op as [|[]];reflexivity. Qed.
End Table.
