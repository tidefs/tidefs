(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
(* The sync supplies the image; recovery supplies the view. The validator
   can only refuse that view. It cannot provide a different receipt. *)
Definition steps {D V A:Type} (sync:(D->A)->A) (recover:D->(V->A)->A)
 (validate:V->A->A) (receipt:V->A) :=
 sync (fun disk=>recover disk (fun view=>validate view (receipt view))).
Section Operation.
Context {Disk View Stamp Error:Type} (denied:Error) (stamp:View->Stamp).
Definition result := ((Error+Stamp)*bool)%type. (* true: still a usable writer *)
Definition refuse (e:Error):result := (inl e,false).
Definition run (live:bool) (after:Error+Disk) (read:Disk->Error+View)
 (target:View->Error+unit):result := if live then
 steps (fun k=>match after with inl e=>refuse e|inr d=>k d end)
       (fun d k=>match read d with inl e=>refuse e|inr v=>k v end)
       (fun v next=>match target v with inl e=>refuse e|inr _=>next end)
       (fun v=>(inr (stamp v),true)) else refuse denied.
Theorem receipt_exact live after read target s : run live after read target=(inr s,true) <->
 live=true /\ exists d v, after=inr d /\ read d=inr v /\ target v=inr tt /\ s=stamp v.
Proof. unfold run,steps,refuse;split.
 - destruct live;[|discriminate];destruct after as [e|d];[discriminate|].
   destruct (read d) as [e|v] eqn:R;[discriminate|];destruct (target v) as [e|[]] eqn:T;[discriminate|].
   intros [= <-];split;[reflexivity|exists d,v;auto].
 - intros (->&d&v&->&R&T&->);rewrite R,T;reflexivity. Qed.
Theorem no_owner after read target : run false after read target=refuse denied.
Proof. reflexivity. Qed.
Theorem failed_sync e read target : run true (inl e) read target=refuse e.
Proof. reflexivity. Qed.
Theorem failed_graph d e read target : read d=inl e -> run true (inr d) read target=refuse e.
Proof. intro R;unfold run,steps;now rewrite R. Qed.
Theorem failed_target d v e read target : read d=inr v -> target v=inl e -> run true (inr d) read target=refuse e.
Proof. intros R T;unfold run,steps;now rewrite R,T. Qed.
End Operation.
