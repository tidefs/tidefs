
(** val negb : bool -> bool **)

let negb = function
| true -> false
| false -> true

(** val fst : ('a1 * 'a2) -> 'a1 **)

let fst = function
| (x, _) -> x

(** val snd : ('a1 * 'a2) -> 'a2 **)

let snd = function
| (_, y) -> y

(** val app : 'a1 list -> 'a1 list -> 'a1 list **)

let rec app l m =
  match l with
  | [] -> m
  | a :: l1 -> a :: (app l1 m)

(** val map : ('a1 -> 'a2) -> 'a1 list -> 'a2 list **)

let rec map f = function
| [] -> []
| a :: l0 -> (f a) :: (map f l0)

(** val repeat : 'a1 -> int -> 'a1 list **)

let rec repeat x n =
  (fun fO fS n -> if n=0 then fO () else fS (n-1))
    (fun _ -> [])
    (fun k -> x :: (repeat x k))
    n

(** val nth_error : 'a1 list -> int -> 'a1 option **)

let rec nth_error l n =
  (fun fO fS n -> if n=0 then fO () else fS (n-1))
    (fun _ -> match l with
              | [] -> None
              | x :: _ -> Some x)
    (fun n0 -> match l with
               | [] -> None
               | _ :: l' -> nth_error l' n0)
    n

(** val list_eq_dec : ('a1 -> 'a1 -> bool) -> 'a1 list -> 'a1 list -> bool **)

let rec list_eq_dec eq_dec l l' =
  match l with
  | [] -> (match l' with
           | [] -> true
           | _ :: _ -> false)
  | a :: l0 ->
    (match l' with
     | [] -> false
     | a0 :: l1 -> if eq_dec a a0 then list_eq_dec eq_dec l0 l1 else false)

type 'a stamp = { access : 'a; modify : 'a; change : 'a }

type mask =
| Same
| AccessOnly
| WriteTimes
| ChangeOnly

(** val changes : mask -> (bool * bool) * bool **)

let changes = function
| Same -> ((false, false), false)
| AccessOnly -> ((true, false), false)
| WriteTimes -> ((false, true), true)
| ChangeOnly -> ((false, false), true)

(** val delta :
    ('a1 -> 'a1 -> bool) -> 'a1 stamp -> 'a1 stamp -> (bool * bool) * bool **)

let delta eqb a b =
  (((negb (eqb a.access b.access)), (negb (eqb a.modify b.modify))),
    (negb (eqb a.change b.change)))

type path =
| File1
| Renamed
| Dir2
| File2
| File3

type sample = path * (int * mask) option

(** val row : sample list **)

let row =
  (File1, None) :: ((File1, (Some ((Stdlib.Int.succ 0),
    AccessOnly))) :: ((File1, (Some ((Stdlib.Int.succ (Stdlib.Int.succ 0)),
    Same))) :: ((File1, (Some ((Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ 0))), Same))) :: ((Dir2, None) :: ((Dir2, (Some
    ((Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ 0))))), WriteTimes))) :: ((File2, None) :: ((File2, (Some
    ((Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ 0))))))),
    AccessOnly))) :: ((Dir2, (Some ((Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    0)))))), Same))) :: ((File3, None) :: ((File3, (Some ((Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ 0)))))))))), Same))) :: ((File1, None) :: ((File1, (Some
    ((Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    0)))))))))))), WriteTimes))) :: ((Renamed, (Some ((Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    0))))))))))))), ChangeOnly))) :: ((File3, (Some ((Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ 0))))))))))), AccessOnly))) :: ((File3,
    (Some ((Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ 0))))))))))))))),
    AccessOnly))) :: ((Dir2, None) :: ((File3, None) :: ((Dir2, (Some
    ((Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ 0))))))))))))))))), Same))) :: ((File3, (Some
    ((Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ 0)))))))))))))))))),
    Same))) :: [])))))))))))))))))))

(** val path_eq : path -> path -> bool **)

let path_eq p q =
  match p with
  | File1 -> (match q with
              | File1 -> true
              | _ -> false)
  | Renamed -> (match q with
                | Renamed -> true
                | _ -> false)
  | Dir2 -> (match q with
             | Dir2 -> true
             | _ -> false)
  | File2 -> (match q with
              | File2 -> true
              | _ -> false)
  | File3 -> (match q with
              | File3 -> true
              | _ -> false)

(** val mask_eq : ((bool * bool) * bool) -> ((bool * bool) * bool) -> bool **)

let mask_eq x y =
  let (a, b) = x in
  let (p, b0) = y in
  let (a0, b1) = a in
  let (b2, b3) = p in
  if a0
  then if b2
       then if b1
            then if b3
                 then if b
                      then if b0 then true else false
                      else if b0 then false else true
                 else false
            else if b3
                 then false
                 else if b
                      then if b0 then true else false
                      else if b0 then false else true
       else false
  else if b2
       then false
       else if b1
            then if b3
                 then if b
                      then if b0 then true else false
                      else if b0 then false else true
                 else false
            else if b3
                 then false
                 else if b
                      then if b0 then true else false
                      else if b0 then false else true

type 'a observed = path * 'a stamp

(** val fitsb :
    ('a1 -> 'a1 -> bool) -> 'a1 stamp list -> path -> (int * mask) option ->
    'a1 observed -> bool **)

let fitsb eqb seen p r o =
  if path_eq (fst o) p
  then (match r with
        | Some y ->
          let (y0, m) = y in
          ((fun fO fS n -> if n=0 then fO () else fS (n-1))
             (fun _ -> false)
             (fun i ->
             match nth_error seen i with
             | Some b ->
               if mask_eq (delta eqb b (snd o)) (changes m)
               then true
               else false
             | None -> false)
             y0)
        | None -> true)
  else false

(** val check :
    ('a1 -> 'a1 -> bool) -> 'a1 stamp list -> (path * (int * mask) option)
    list -> 'a1 observed list -> bool **)

let rec check eqb seen plan obs =
  match plan with
  | [] -> (match obs with
           | [] -> true
           | _ :: _ -> false)
  | y :: ps ->
    let (p, r) = y in
    (match obs with
     | [] -> false
     | o :: os ->
       (&&) (fitsb eqb seen p r o)
         (check eqb (app seen ((snd o) :: [])) ps os))

type verdict =
| Match
| FieldMismatch
| Incomplete

(** val classify :
    ('a1 -> 'a1 -> bool) -> 'a1 stamp list -> (path * (int * mask) option)
    list -> 'a1 observed list -> verdict **)

let classify eqb seen plan obs =
  if list_eq_dec path_eq (map fst plan) (map fst obs)
  then if check eqb seen plan obs then Match else FieldMismatch
  else Incomplete

type mount_phase =
| RelRW
| NodiRW
| NoRW
| StrictRW
| StrictRO
| NoRO

(** val rw_phases : mount_phase list **)

let rw_phases =
  app (repeat RelRW (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ 0))))
    (app
      (repeat NodiRW (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
        (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ 0)))))))
      (app
        (repeat NoRW (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
          (Stdlib.Int.succ (Stdlib.Int.succ 0))))))
        (repeat StrictRW (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
          (Stdlib.Int.succ 0)))))))

(** val phases : mount_phase list **)

let phases =
  app rw_phases (repeat StrictRO (Stdlib.Int.succ (Stdlib.Int.succ 0)))

(** val phase_eq : mount_phase -> mount_phase -> bool **)

let phase_eq x y =
  match x with
  | RelRW -> (match y with
              | RelRW -> true
              | _ -> false)
  | NodiRW -> (match y with
               | NodiRW -> true
               | _ -> false)
  | NoRW -> (match y with
             | NoRW -> true
             | _ -> false)
  | StrictRW -> (match y with
                 | StrictRW -> true
                 | _ -> false)
  | StrictRO -> (match y with
                 | StrictRO -> true
                 | _ -> false)
  | NoRO -> (match y with
             | NoRO -> true
             | _ -> false)

type access_op =
| ReadFile of path
| ListDir of path

(** val receipts : (int * access_op) list **)

let receipts =
  ((Stdlib.Int.succ (Stdlib.Int.succ 0)), (ReadFile
    File1)) :: (((Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ 0))),
    (ReadFile File1)) :: (((Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ 0)))))))), (ReadFile File2)) :: (((Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ 0))))))))))), (ReadFile
    File3)) :: (((Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    0))))))))))))))), (ReadFile File3)) :: (((Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ 0)))))))))))))))), (ReadFile
    File3)) :: (((Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    0))))))))))))))))))), (ListDir Dir2)) :: (((Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ 0))))))))))))))))))), (ReadFile
    File3)) :: [])))))))

(** val receipt_eq : (int * access_op) -> (int * access_op) -> bool **)

let receipt_eq x y =
  let (a, b) = x in
  let (n, a0) = y in
  if let rec f n0 x0 =
       (fun fO fS n -> if n=0 then fO () else fS (n-1))
         (fun _ ->
         (fun fO fS n -> if n=0 then fO () else fS (n-1))
           (fun _ -> true)
           (fun _ -> false)
           x0)
         (fun n1 ->
         (fun fO fS n -> if n=0 then fO () else fS (n-1))
           (fun _ -> false)
           (fun n2 -> f n1 n2)
           x0)
         n0
     in f a n
  then (match b with
        | ReadFile p ->
          (match a0 with
           | ReadFile p0 ->
             (match p with
              | File1 -> (match p0 with
                          | File1 -> true
                          | _ -> false)
              | Renamed -> (match p0 with
                            | Renamed -> true
                            | _ -> false)
              | Dir2 -> (match p0 with
                         | Dir2 -> true
                         | _ -> false)
              | File2 -> (match p0 with
                          | File2 -> true
                          | _ -> false)
              | File3 -> (match p0 with
                          | File3 -> true
                          | _ -> false))
           | ListDir _ -> false)
        | ListDir p ->
          (match a0 with
           | ReadFile _ -> false
           | ListDir p0 ->
             (match p with
              | File1 -> (match p0 with
                          | File1 -> true
                          | _ -> false)
              | Renamed -> (match p0 with
                            | Renamed -> true
                            | _ -> false)
              | Dir2 -> (match p0 with
                         | Dir2 -> true
                         | _ -> false)
              | File2 -> (match p0 with
                          | File2 -> true
                          | _ -> false)
              | File3 -> (match p0 with
                          | File3 -> true
                          | _ -> false))))
  else false

(** val on_scratch :
    ('a1 -> 'a1 -> bool) -> (int * access_op) list -> mount_phase list -> 'a1
    observed list -> verdict **)

let on_scratch eqb accesses seen_modes samples =
  if list_eq_dec receipt_eq accesses receipts
  then if list_eq_dec phase_eq seen_modes phases
       then classify eqb [] row samples
       else Incomplete
  else Incomplete

(** val no_ro_phases : mount_phase list **)

let no_ro_phases =
  app rw_phases (repeat NoRO (Stdlib.Int.succ (Stdlib.Int.succ 0)))

(** val matched_under_no_ro :
    ('a1 -> 'a1 -> bool) -> (int * access_op) list -> mount_phase list -> 'a1
    observed list -> bool **)

let matched_under_no_ro eqb a modes samples =
  if list_eq_dec receipt_eq a receipts
  then if list_eq_dec phase_eq modes no_ro_phases
       then check eqb [] row samples
       else false
  else false
