(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool PeanoNat Strings.String.
Inductive evidence := BeforeWindow | Witnessed.
Inductive prior := Missing | Live (kind:bool) | Dead (kind:bool) (revision:nat) (ev:evidence).
Definition isolated_with {B} (both:B->B->B) same_kind dated siblings lifecycle placement :=
 both (both (both (both same_kind dated) siblings) lifecycle) placement.
Definition classify (old:option prior) kind revision g siblings lifecycle placement :=
 match old with None=>Some BeforeWindow | Some Missing=>None
 | Some (Live k)=>if isolated_with andb (Bool.eqb k kind) (revision =? g) siblings lifecycle placement then Some Witnessed else None
 | Some (Dead k v ev)=>if Bool.eqb k kind && (v =? revision) then Some ev else None end.
Theorem witness_exact k kind rev g s l p : classify (Some(Live k)) kind rev g s l p=Some Witnessed <->
 k=kind /\ rev=g /\ s=true /\ l=true /\ p=true.
Proof. unfold classify,isolated_with. destruct k,kind,s,l,p;cbn;destruct (Nat.eqb_spec rev g);subst;cbn;intuition congruence. Qed.
Theorem carry_exact k kind v rev ev reported g s l p : classify (Some(Dead k v ev)) kind rev g s l p=Some reported <-> k=kind /\ v=rev /\ ev=reported.
Proof. destruct k,kind;cbn;destruct (Nat.eqb_spec v rev);subst;cbn;intuition congruence. Qed.
Theorem no_invented_origin k v g s l p : classify None k v g s l p=Some BeforeWindow /\ classify (Some Missing) k v g s l p=None.
Proof. split;reflexivity. Qed.
Local Open Scope string_scope.
Definition code := isolated_with (fun a b=>a++" && "++b) "record.matches(prior)" "record.generation == root.stamp.generation" "siblings_unchanged" "root.roots.lifecycle == old.root.roots.lifecycle" "placement".
Set Printing Width 1000.
Redirect "retired-inventory" Eval vm_compute in code.
