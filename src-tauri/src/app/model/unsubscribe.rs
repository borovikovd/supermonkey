#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mailto {
    pub to: String,
    pub subject: String,
    pub body: String,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ListUnsubscribe {
    pub one_click: Option<String>,
    pub mailto: Option<Mailto>,
    pub url: Option<String>,
}
