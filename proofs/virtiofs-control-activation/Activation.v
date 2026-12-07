(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool Strings.String.
Import ListNotations.
Inductive queue := High | Requests.
Inductive part := Num | Addr | Base | Kick | Call | Enabled.
Inductive slot := Ram | Ring (q:queue) (p:part).
Definition parts := [Num;Addr;Base;Kick;Call;Enabled].
Definition eqslot : forall a b:slot, {a=b}+{a<>b}. Proof. decide equality;decide equality. Defined.
Definition image := slot->bool.
Definition set (s:image) k b : image := fun i=>if eqslot i k then b else s i.
Definition complete (s:image) q := forallb (fun p=>s (Ring q p)) parts.
Definition ready (s:image) := s Ram && complete s High && complete s Requests.
Lemma every_part p : In p parts. Proof. destruct p;cbn;tauto. Qed.
Lemma queue_exact s q : complete s q=true <-> forall p,s (Ring q p)=true.
Proof. unfold complete;rewrite forallb_forall;split;intros H p;[apply H;apply every_part|auto]. Qed.
Theorem ready_exact s : ready s=true <-> forall k,s k=true.
Proof. unfold ready;rewrite !andb_true_iff,!queue_exact;split. intros [[R H] Q] [|[] p];auto. intro H;repeat split;intros;apply H. Qed.
Inductive state := Pending (s:image) | Running | Closed.
Definition finish s valid := if ready s then (if valid:bool then (Running,true) else (Closed,false)) else (Pending s,false).
Inductive event := Install (k:slot) | Enable (q:queue) (b:bool) | Stop.
Definition step st ev valid := match st with Pending s=>match ev with
 | Stop=>(Closed,false) | Install k=>if s k then (Closed,false) else finish (set s k true) valid
 | Enable q b=>finish (set s (Ring q Enabled) b) valid end
 | Running|Closed=>(Closed,false) end.
Theorem starts_exact s v : snd(finish s v)=true <-> (forall k,s k=true) /\ v=true.
Proof. rewrite <-ready_exact. unfold finish;destruct(ready s),v;cbn;intuition discriminate. Qed.
Theorem missing_never_starts s v k : s k=false -> snd(finish s v)=false.
Proof. intro H;destruct(snd(finish s v)) eqn:E;auto;apply starts_exact in E as [A _];rewrite A in H;discriminate. Qed.
Theorem no_duplicate s k v : s k=true -> step (Pending s) (Install k) v=(Closed,false).
Proof. cbn;intros H;rewrite H;reflexivity. Qed.
Theorem disable_blocks s q v : snd(step (Pending s) (Enable q false) v)=false.
Proof. cbn;apply (missing_never_starts _ _ (Ring q Enabled));unfold set;destruct(eqslot _ _);congruence. Qed.
Theorem one_shot ev v : step Running ev v=(Closed,false) /\ step Closed ev v=(Closed,false). Proof. split;reflexivity. Qed.
Open Scope string_scope.
Definition field p := match p with Num=>"self.num.is_some()"|Addr=>"self.addr.is_some()"|Base=>"self.base.is_some()"|Kick=>"self.kick.is_some()"|Call=>"self.call.is_some()"|Enabled=>"self.enabled" end.
Inductive requirement := Memory | Queue (q:queue).
Definition required := [Memory;Queue High;Queue Requests].
Definition met s r := match r with Memory=>s Ram|Queue q=>complete s q end.
Lemma requirements_exact s : forallb (met s) required=ready s.
Proof. unfold ready;cbn [required forallb met];destruct(s Ram),(complete s High),(complete s Requests);reflexivity. Qed.
Definition gate r := match r with Memory=>"self.ram.is_some()"|Queue High=>"self.queues[0].ready()"|Queue Requests=>"self.queues[1].ready()" end.
Set Printing Width 1000.
Redirect "activation-queue" Eval vm_compute in String.concat " && " (List.map field parts).
Redirect "activation-ready" Eval vm_compute in String.concat " && " (List.map gate required).
