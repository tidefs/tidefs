(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool Arith Lia Strings.String.
Import ListNotations.
Inductive lane := Hiprio | Ordinary.
Definition schedule := [Hiprio;Ordinary].
(* One lane visit attempts at most its current FIFO head. A completed visit
   may have observed an empty queue. Failure may follow a guest-visible store. *)
Fixpoint visits (ok:lane->bool) plan := match plan with []=>[] | q::rest=>q::(if ok q then visits ok rest else []) end.
Theorem priority_before_ordinary ok : visits ok schedule = if ok Hiprio then [Hiprio;Ordinary] else [Hiprio].
Proof. simpl;destruct(ok Hiprio),(ok Ordinary);reflexivity. Qed.
Theorem no_second_attempt ok : NoDup(visits ok schedule).
Proof. rewrite priority_before_ordinary; destruct(ok Hiprio);repeat constructor;simpl;intuition discriminate. Qed.
Definition retire {A} (xs:list A) := tl xs.
(* arrivals i is the ordered list appended after turn i. No constraint on
   ordinary demand. Continued calls and successful terminating visits are
   hypotheses; these are service opportunities, not a time bound. *)
Fixpoint remaining {A} (n:nat) (xs:list A) (arrivals:nat->list A) := match n with
 | 0=>xs | S i=>remaining i (retire xs ++ arrivals 0) (fun k=>arrivals (S k)) end.
Theorem pending_head_due {A} (ahead:list A) target tail arrivals :
 exists later, remaining (List.length ahead) (ahead ++ target::tail) arrivals=target::later.
Proof. revert target tail arrivals;induction ahead as [|h t IH];intros;cbn;[eauto|].
 rewrite <- app_assoc;apply IH. Qed.
(* Project the two-lane successful schedule onto the hiprio FIFO. Ordinary
   arrivals and initial occupancy are arbitrary at every turn. *)
Definition visit {A B} (s:list A * list B) q := match q with
 | Hiprio=>(retire (fst s), snd s) | Ordinary=>(fst s, retire (snd s)) end.
Fixpoint turns {A B} (n:nat) (s:list A * list B) (ha:nat->list A) (ra:nat->list B) := match n with
 | 0=>s | S i=>let '(h,r) := fold_left visit (visits (fun _=>true) schedule) s in
    turns i (h++ha 0,r++ra 0) (fun k=>ha(S k)) (fun k=>ra(S k)) end.
Theorem hiprio_projection {A B} n (hs:list A) (rs:list B) ha ra :
 fst(turns n (hs,rs) ha ra)=remaining n hs ha.
Proof. revert hs rs ha ra;induction n;simpl;auto. Qed.
Theorem full_ordinary_cannot_delay_head {A B} (ahead:list A) target tail (rs:list B) ha ra :
 exists later, fst(turns (List.length ahead) (ahead++target::tail,rs) ha ra)=target::later.
Proof. rewrite hiprio_projection;apply pending_head_due. Qed.
Inductive status := Failed | Stopped (cursor:nat).
Inductive report := HiprioError | AfterHiprio (cursor:nat) (requests:status).
Definition observed h r := match h with Failed=>HiprioError | Stopped n=>AfterHiprio n r end.
Theorem ordinary_error_keeps_hiprio n : observed (Stopped n) Failed=AfterHiprio n Failed.
Proof. reflexivity. Qed.
Open Scope string_scope.
Definition token lane := match lane with Hiprio=>"let hiprio = self.step_forget()?;" | Ordinary=>"let requests = self.step_lookup();" end.
Set Printing Width 1000.
Redirect "turn" Eval vm_compute in ("{ " ++ String.concat " " (List.map token schedule) ++ " Ok(FileTurn { hiprio, requests }) }").
