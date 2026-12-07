(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool Lia.
Import ListNotations.
Section Evidence.
 Context {Id:Type} (fresh:nat->Id).
 Hypothesis distinct:forall i j,fresh i=fresh j->i=j.
 Inductive field := Barrier | Durability.
 Definition fields := [Barrier;Durability].
 Definition index start f := match f with Barrier=>start|Durability=>S start end.
 Definition references start := map (fun f=>fresh (index start f)) fields.
 Theorem distinct_fields start : fresh (index start Barrier)<>fresh (index start Durability).
 Proof. intros E;apply distinct in E;simpl in E;lia. Qed.
 Theorem disjoint_barriers a b x : a+length fields<=b -> In x (references a) -> ~In x (references b).
 Proof. simpl. intros Bound [A|[A|[]]] [B|[B|[]]];rewrite <-A in B;apply distinct in B;lia. Qed.
End Evidence.
Definition outstanding {B} (neg:B->B) (both:B->B->B) (sealed invalidated:B) :=
 both (neg sealed) (neg invalidated).
Definition pending := outstanding negb andb.
Definition settle synced sealed invalidated := if synced && pending sealed invalidated then (true,true) else (sealed,false).
Theorem collected_exact sync s i : snd (settle sync s i)=true <-> sync=true /\ s=false /\ i=false.
Proof. destruct sync,s,i; simpl;intuition congruence. Qed.
Theorem failed_sync_unchanged s i : settle false s i=(s,false).
Proof. reflexivity. Qed.

(* Preserve log order. A successful clean flush has no covered IDs; a failed
   sync contributes none, regardless of the previous state of the log. *)
Section Coverage.
 Context {Id:Type}.
 Record row := Row { ident:Id; sealed:bool; invalidated:bool }.
 Fixpoint cover sync (rows:list row) : list Id := match rows with
 | [] => []
 | r :: rest => let ids := cover sync rest in
     if snd (settle sync (sealed r) (invalidated r)) then ident r :: ids else ids end.
 Theorem coverage_exact sync rows : cover sync rows =
   if sync then map ident (filter (fun r => pending (sealed r) (invalidated r)) rows) else [].
 Proof. induction rows as [|[k s i] rest IH]; destruct sync; simpl; auto;
   rewrite IH; destruct s,i; reflexivity. Qed.
 Corollary clean_no_record rows : Forall (fun r => pending (sealed r) (invalidated r)=false) rows -> cover true rows=[].
 Proof. induction 1; cbn; auto. unfold settle; cbn; now rewrite H, IHForall. Qed.
End Coverage.
